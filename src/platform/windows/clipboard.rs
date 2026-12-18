use crate::clipboard::{ClipboardCommand, ClipboardContent, ClipboardEvent, ClipboardHandle};
use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::{copy_nonoverlapping, null_mut};
use std::time::Duration;
use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GHND};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const MAX_DIB_BYTES: usize = 64 * 1024 * 1024;
const MAX_DIM: usize = 8192;

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

fn open_clipboard_retry() -> Option<ClipboardGuard> {
    for _ in 0..8 {
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            return Some(ClipboardGuard);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

fn png_format_id() -> Option<u32> {
    let name: Vec<u16> = "PNG\0".encode_utf16().collect();
    let id = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    if id == 0 {
        None
    } else {
        Some(id)
    }
}

fn read_global_bytes(handle: HANDLE, max_bytes: usize) -> Option<Vec<u8>> {
    if handle.is_null() {
        return None;
    }
    let size = unsafe { GlobalSize(handle as HGLOBAL) };
    if size == 0 || size > max_bytes {
        return None;
    }
    let ptr = unsafe { GlobalLock(handle as HGLOBAL) } as *const u8;
    if ptr.is_null() {
        return None;
    }
    let mut out = vec![0u8; size];
    unsafe {
        copy_nonoverlapping(ptr, out.as_mut_ptr(), size);
        GlobalUnlock(handle as HGLOBAL);
    }
    Some(out)
}

fn write_global_format(format: u32, data: &[u8]) -> bool {
    if data.is_empty() {
        return false;
    }
    let hmem = unsafe { GlobalAlloc(GHND, data.len()) };
    if hmem.is_null() {
        return false;
    }
    let ptr = unsafe { GlobalLock(hmem) } as *mut u8;
    if ptr.is_null() {
        unsafe { GlobalFree(hmem) };
        return false;
    }
    unsafe {
        copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        GlobalUnlock(hmem);
        // SetClipboardData takes ownership of `hmem` on success; free on failure.
        if SetClipboardData(format, hmem as HANDLE).is_null() {
            GlobalFree(hmem);
            return false;
        }
    }
    true
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let b = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_i32_le(buf: &[u8], off: usize) -> Option<i32> {
    let b = buf.get(off..off + 4)?;
    Some(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn encode_rgba_to_png(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return None;
    }
    if rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
    }
    Some(out)
}

fn decode_png_to_rgba(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let out_size = reader.output_buffer_size();
    if out_size == 0 || out_size > MAX_DIB_BYTES {
        return None;
    }
    let mut buf = vec![0u8; out_size];
    let info = reader.next_frame(&mut buf).ok()?;
    let w = info.width as usize;
    let h = info.height as usize;
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
        return None;
    }
    let slice = buf.get(..info.buffer_size())?;
    let rgba = match info.color_type {
        png::ColorType::Rgba => slice.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(w.checked_mul(h)?.checked_mul(4)?);
            for chunk in slice.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(w.checked_mul(h)?.checked_mul(4)?);
            for &g in slice {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(w.checked_mul(h)?.checked_mul(4)?);
            for chunk in slice.chunks_exact(2) {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        _ => return None,
    };
    Some((w, h, rgba))
}

/// Safe, bounds-checked parser for Windows `CF_DIB` (`BITMAPINFOHEADER`, 24/32-bit uncompressed).
fn dib_to_rgba(dib: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let header_size = read_u32_le(dib, 0)? as usize;
    if header_size < 40 || header_size > dib.len() {
        return None;
    }
    let w_raw = read_i32_le(dib, 4)?;
    let h_raw = read_i32_le(dib, 8)?;
    if w_raw <= 0 || h_raw == 0 {
        return None;
    }
    let w = w_raw as usize;
    let top_down = h_raw < 0;
    let h = h_raw.unsigned_abs() as usize;
    if w > MAX_DIM || h > MAX_DIM {
        return None;
    }
    let bpp = read_u16_le(dib, 14)? as usize;
    let compression = read_u32_le(dib, 16)?;
    let clr_used = read_u32_le(dib, 32)? as usize;

    let masks_len = if compression == BI_BITFIELDS && header_size == 40 {
        12
    } else {
        0
    };
    if compression != BI_RGB && compression != BI_BITFIELDS {
        return None;
    }
    if bpp != 24 && bpp != 32 {
        return None;
    }

    let palette_len = clr_used.checked_mul(4)?;
    let pixel_offset = header_size.checked_add(masks_len)?.checked_add(palette_len)?;
    let row_stride = match bpp {
        24 => w.checked_mul(3)?.checked_add(3)? & !3,
        32 => w.checked_mul(4)?,
        _ => return None,
    };
    let needed = pixel_offset.checked_add(row_stride.checked_mul(h)?)?;
    if needed > dib.len() {
        return None;
    }

    let mut rgba = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
    let mut any_nonzero_alpha = false;
    for dst_y in 0..h {
        let src_y = if top_down { dst_y } else { h - 1 - dst_y };
        let src_row_start = pixel_offset + src_y * row_stride;
        let dst_row_start = dst_y * w * 4;
        if bpp == 32 {
            for x in 0..w {
                let s = src_row_start + x * 4;
                let d = dst_row_start + x * 4;
                let a = dib[s + 3];
                if a != 0 {
                    any_nonzero_alpha = true;
                }
                rgba[d] = dib[s + 2];     // R
                rgba[d + 1] = dib[s + 1]; // G
                rgba[d + 2] = dib[s];     // B
                rgba[d + 3] = a;          // A
            }
        } else {
            for x in 0..w {
                let s = src_row_start + x * 3;
                let d = dst_row_start + x * 4;
                rgba[d] = dib[s + 2];     // R
                rgba[d + 1] = dib[s + 1]; // G
                rgba[d + 2] = dib[s];     // B
                rgba[d + 3] = 255;
            }
            any_nonzero_alpha = true;
        }
    }
    // Paint/GDI often leave the alpha byte zeroed in 32-bit BI_RGB bitmaps.
    if !any_nonzero_alpha {
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    Some((w, h, rgba))
}

/// Build a universal 40-byte `BITMAPINFOHEADER` bottom-up 32-bit `CF_DIB` buffer.
fn rgba_to_dib(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    let pixel_bytes = width.checked_mul(height)?.checked_mul(4)?;
    if rgba.len() != pixel_bytes {
        return None;
    }
    let total = 40usize.checked_add(pixel_bytes)?;
    let mut out = vec![0u8; total];
    out[0..4].copy_from_slice(&40u32.to_le_bytes()); // biSize
    out[4..8].copy_from_slice(&(width as i32).to_le_bytes()); // biWidth
    out[8..12].copy_from_slice(&(height as i32).to_le_bytes()); // biHeight (positive = bottom-up)
    out[12..14].copy_from_slice(&1u16.to_le_bytes()); // biPlanes
    out[14..16].copy_from_slice(&32u16.to_le_bytes()); // biBitCount
    out[16..20].copy_from_slice(&BI_RGB.to_le_bytes()); // biCompression
    out[20..24].copy_from_slice(&(pixel_bytes as u32).to_le_bytes()); // biSizeImage

    for y in 0..height {
        let src_row = (height - 1 - y) * width * 4;
        let dst_row = 40 + y * width * 4;
        for x in 0..width {
            let s = src_row + x * 4;
            let d = dst_row + x * 4;
            out[d] = rgba[s + 2];     // B
            out[d + 1] = rgba[s + 1]; // G
            out[d + 2] = rgba[s];     // R
            out[d + 3] = rgba[s + 3]; // A
        }
    }
    Some(out)
}

fn read_windows_clipboard(png_fmt: Option<u32>, max_bytes: usize) -> Option<ClipboardContent> {
    let _guard = open_clipboard_retry()?;

    // 1. Prefer UTF-16 text (CF_UNICODETEXT)
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } != 0 {
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
        let max_utf16_bytes = max_bytes.saturating_mul(2).saturating_add(4);
        if let Some(raw) = read_global_bytes(handle, max_utf16_bytes) {
            let mut u16s = Vec::with_capacity(raw.len() / 2);
            for pair in raw.chunks_exact(2) {
                let code = u16::from_le_bytes([pair[0], pair[1]]);
                if code == 0 {
                    break;
                }
                u16s.push(code);
            }
            if !u16s.is_empty() {
                let text = String::from_utf16_lossy(&u16s);
                if !text.is_empty() && text.len() <= max_bytes {
                    return Some(ClipboardContent::Text(text));
                }
            }
        }
        return None;
    }

    // 2. Fast path: raw PNG format passthrough (zero decode/re-encode for Win+Shift+S / browsers!)
    if let Some(id) = png_fmt {
        if unsafe { IsClipboardFormatAvailable(id) } != 0 {
            let handle = unsafe { GetClipboardData(id) };
            if let Some(bytes) = read_global_bytes(handle, max_bytes) {
                if bytes.len() >= PNG_SIG.len() && &bytes[..8] == PNG_SIG {
                    return Some(ClipboardContent::Png(bytes));
                }
            }
        }
    }

    // 3. Fallback: uncompressed 24/32-bit CF_DIB bitmap -> PNG
    if unsafe { IsClipboardFormatAvailable(CF_DIB) } != 0 {
        let handle = unsafe { GetClipboardData(CF_DIB) };
        if let Some(dib) = read_global_bytes(handle, MAX_DIB_BYTES) {
            if let Some((w, h, rgba)) = dib_to_rgba(&dib) {
                if let Some(png) = encode_rgba_to_png(w, h, &rgba) {
                    if !png.is_empty() && png.len() <= max_bytes {
                        return Some(ClipboardContent::Png(png));
                    }
                }
            }
        }
    }

    None
}

fn write_windows_clipboard(png_fmt: Option<u32>, content: &ClipboardContent) -> bool {
    let Some(_guard) = open_clipboard_retry() else {
        return false;
    };
    if unsafe { EmptyClipboard() } == 0 {
        return false;
    }
    match content {
        ClipboardContent::Text(text) => {
            let mut bytes = Vec::with_capacity((text.len() + 1) * 2);
            for u in text.encode_utf16() {
                bytes.extend_from_slice(&u.to_le_bytes());
            }
            bytes.extend_from_slice(&0u16.to_le_bytes());
            write_global_format(CF_UNICODETEXT, &bytes)
        }
        ClipboardContent::Png(png_bytes) => {
            let mut ok = false;
            if let Some(id) = png_fmt {
                ok |= write_global_format(id, png_bytes);
            }
            if let Some((w, h, rgba)) = decode_png_to_rgba(png_bytes) {
                if let Some(dib) = rgba_to_dib(w, h, &rgba) {
                    ok |= write_global_format(CF_DIB, &dib);
                }
            }
            ok
        }
    }
}

pub fn spawn_windows_clipboard(mut enabled: bool, mut max_bytes: usize) -> ClipboardHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ClipboardCommand>();
    let (event_tx, event_rx) = mpsc::unbounded_channel::<ClipboardEvent>();

    std::thread::Builder::new()
        .name("lan-flow-win-clipboard".into())
        .spawn(move || {
            let png_fmt = png_format_id();
            let _ = event_tx.send(ClipboardEvent::Status(
                "Clipboard sync ready (Direct Win32)".into(),
            ));

            let mut last_seq: u32 = unsafe { GetClipboardSequenceNumber() };
            let mut last_hash: Option<[u8; 32]> = None;

            loop {
                let step = catch_unwind(AssertUnwindSafe(|| {
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        match cmd {
                            ClipboardCommand::ApplyRemote(content) => {
                                if !enabled {
                                    continue;
                                }
                                last_hash = Some(content.hash());
                                let _ = write_windows_clipboard(png_fmt, &content);
                                last_seq = unsafe { GetClipboardSequenceNumber() };
                            }
                            ClipboardCommand::SetEnabled(e) => {
                                enabled = e;
                            }
                            ClipboardCommand::SetMaxBytes(m) => {
                                max_bytes = m;
                            }
                            ClipboardCommand::Shutdown => return false,
                        }
                    }

                    // Zero-cost sequence counter check (only opens clipboard when something changed).
                    let seq = unsafe { GetClipboardSequenceNumber() };
                    if enabled && seq != last_seq {
                        last_seq = seq;
                        // Give the source app a moment to finish writing & release the clipboard lock.
                        std::thread::sleep(Duration::from_millis(50));
                        if let Some(content) = read_windows_clipboard(png_fmt, max_bytes) {
                            let h = content.hash();
                            if last_hash != Some(h) {
                                last_hash = Some(h);
                                let _ = event_tx.send(ClipboardEvent::LocalChanged(content));
                            }
                        }
                    }
                    true
                }));

                match step {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(_) => {
                        let _ = event_tx.send(ClipboardEvent::Error(
                            "Skipped malformed clipboard item safely".into(),
                        ));
                        last_seq = unsafe { GetClipboardSequenceNumber() };
                    }
                }

                std::thread::sleep(Duration::from_millis(120));
            }
        })
        .expect("failed to spawn windows clipboard thread");

    ClipboardHandle {
        cmd_tx,
        event_rx,
        wake_fn: Box::new(|| {}),
    }
}
