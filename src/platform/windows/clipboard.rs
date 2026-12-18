use crate::clipboard::{ClipboardCommand, ClipboardContent, ClipboardEvent, ClipboardHandle};
use std::borrow::Cow;
use std::io::Cursor;
use std::time::Duration;
use tokio::sync::mpsc;
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;

fn encode_rgba_to_png(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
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
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let slice = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => slice.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in slice.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in slice {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in slice.chunks_exact(2) {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        _ => return None,
    };
    Some((info.width as usize, info.height as usize, rgba))
}

pub fn spawn_windows_clipboard(mut enabled: bool, mut max_bytes: usize) -> ClipboardHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ClipboardCommand>();
    let (event_tx, event_rx) = mpsc::unbounded_channel::<ClipboardEvent>();

    std::thread::Builder::new()
        .name("lan-flow-win-clipboard".into())
        .spawn(move || {
            let mut cb = match arboard::Clipboard::new() {
                Ok(c) => {
                    let _ = event_tx.send(ClipboardEvent::Status(
                        "Clipboard sync ready (Windows Win32)".into(),
                    ));
                    c
                }
                Err(e) => {
                    let _ = event_tx.send(ClipboardEvent::Error(format!(
                        "Windows clipboard init failed: {e}"
                    )));
                    return;
                }
            };

            let mut last_seq: u32 = unsafe { GetClipboardSequenceNumber() };
            let mut last_hash: Option<[u8; 32]> = None;

            loop {
                // Drain incoming remote clipboard updates
                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        ClipboardCommand::ApplyRemote(content) => {
                            if !enabled {
                                continue;
                            }
                            last_hash = Some(content.hash());
                            match content {
                                ClipboardContent::Text(text) => {
                                    let _ = cb.set_text(text);
                                }
                                ClipboardContent::Png(bytes) => {
                                    if let Some((width, height, rgba)) = decode_png_to_rgba(&bytes) {
                                        let img = arboard::ImageData {
                                            width,
                                            height,
                                            bytes: Cow::Owned(rgba),
                                        };
                                        let _ = cb.set_image(img);
                                    }
                                }
                            }
                            last_seq = unsafe { GetClipboardSequenceNumber() };
                        }
                        ClipboardCommand::SetEnabled(e) => {
                            enabled = e;
                        }
                        ClipboardCommand::SetMaxBytes(m) => {
                            max_bytes = m;
                        }
                        ClipboardCommand::Shutdown => return,
                    }
                }

                // Zero-cost Win32 clipboard sequence counter check
                let seq = unsafe { GetClipboardSequenceNumber() };
                if enabled && seq != last_seq {
                    last_seq = seq;
                    // Brief settle delay so source app releases OpenClipboard lock cleanly.
                    std::thread::sleep(Duration::from_millis(35));
                    let found = if let Ok(text) = cb.get_text() {
                        if !text.is_empty() && text.len() <= max_bytes {
                            Some(ClipboardContent::Text(text))
                        } else {
                            None
                        }
                    } else if let Ok(img) = cb.get_image() {
                        encode_rgba_to_png(img.width, img.height, &img.bytes)
                            .filter(|b| !b.is_empty() && b.len() <= max_bytes)
                            .map(ClipboardContent::Png)
                    } else {
                        None
                    };

                    if let Some(content) = found {
                        let h = content.hash();
                        if last_hash != Some(h) {
                            last_hash = Some(h);
                            let _ = event_tx.send(ClipboardEvent::LocalChanged(content));
                        }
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
