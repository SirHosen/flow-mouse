use crate::engine::UiAction;
use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW,
    LoadIconW, PostMessageW, PostQuitMessage, RegisterClassExW, SetForegroundWindow,
    TrackPopupMenu, TranslateMessage, HICON, IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WM_USER, WNDCLASSEXW,
};

const TRAY_CLASS_NAME: &str = "LanFlowBackgroundTray\0";
const WM_TRAY_ICON: u32 = WM_USER + 101;
const ID_OPEN_GUI: usize = 1001;
const ID_FORCE_RELEASE: usize = 1002;
const ID_QUIT: usize = 1003;

const ICON_RGBA: &[u8] = include_bytes!("../../../assets/icon-64.rgba");
const ICON_SIZE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayExitReason {
    OpenGui,
    Quit,
}

struct TrayState {
    action_tx: mpsc::UnboundedSender<UiAction>,
    exit_reason: TrayExitReason,
}

thread_local! {
    static TRAY_STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Ask any already-running Windows background tray instance to exit cleanly so a newly
/// launched GUI (or daemon) can take over port 24800 with zero ghost tray icons.
pub fn stop_existing_background_instance() {
    let class_w: Vec<u16> = TRAY_CLASS_NAME.encode_utf16().collect();
    let existing = unsafe { FindWindowW(class_w.as_ptr(), null()) };
    if existing.is_null() {
        return;
    }
    unsafe {
        PostMessageW(existing, WM_CLOSE, 0, 0);
    }
    let deadline = Instant::now() + Duration::from_millis(700);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
        let still = unsafe { FindWindowW(class_w.as_ptr(), null()) };
        if still.is_null() {
            // Give the exiting daemon a brief moment to close TCP :24800 cleanly.
            std::thread::sleep(Duration::from_millis(200));
            break;
        }
    }
}

/// Build a native 32bpp Win32 `HICON` from our embedded 64x64 RGBA logo.
fn create_brand_icon() -> (HICON, bool) {
    if ICON_RGBA.len() == ICON_SIZE * ICON_SIZE * 4 {
        let mut bgra = vec![0u8; ICON_RGBA.len()];
        let mut and_mask = vec![0u8; (ICON_SIZE / 8) * ICON_SIZE];
        for i in 0..(ICON_SIZE * ICON_SIZE) {
            let r = ICON_RGBA[i * 4];
            let g = ICON_RGBA[i * 4 + 1];
            let b = ICON_RGBA[i * 4 + 2];
            let a = ICON_RGBA[i * 4 + 3];
            bgra[i * 4] = b;
            bgra[i * 4 + 1] = g;
            bgra[i * 4 + 2] = r;
            bgra[i * 4 + 3] = a;
            if a == 0 {
                let byte_idx = i / 8;
                let bit_idx = 7 - (i % 8);
                and_mask[byte_idx] |= 1u8 << bit_idx;
            }
        }
        let hicon = unsafe {
            CreateIcon(
                null_mut(),
                ICON_SIZE as i32,
                ICON_SIZE as i32,
                1,
                32,
                and_mask.as_ptr(),
                bgra.as_ptr(),
            )
        };
        if !hicon.is_null() {
            return (hicon, true);
        }
    }
    let fallback = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
    (fallback, false)
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_ICON => {
            let event = (lparam & 0xFFFF) as u32;
            if event == WM_LBUTTONUP || event == WM_LBUTTONDBLCLK {
                TRAY_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        st.exit_reason = TrayExitReason::OpenGui;
                    }
                });
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
                return 0;
            }
            if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                let menu = CreatePopupMenu();
                if !menu.is_null() {
                    let open_w = to_wide("Open LAN Flow");
                    let rel_w = to_wide("Release Stuck Cursor");
                    let quit_w = to_wide("Quit LAN Flow");
                    AppendMenuW(menu, MF_STRING, ID_OPEN_GUI, open_w.as_ptr());
                    AppendMenuW(menu, MF_STRING, ID_FORCE_RELEASE, rel_w.as_ptr());
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                    AppendMenuW(menu, MF_STRING, ID_QUIT, quit_w.as_ptr());

                    let mut pt = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut pt);
                    SetForegroundWindow(hwnd);
                    let chosen = TrackPopupMenu(
                        menu,
                        TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                        pt.x,
                        pt.y,
                        0,
                        hwnd,
                        null(),
                    ) as usize;
                    DestroyMenu(menu);

                    match chosen {
                        ID_OPEN_GUI => {
                            TRAY_STATE.with(|cell| {
                                if let Some(st) = cell.borrow_mut().as_mut() {
                                    st.exit_reason = TrayExitReason::OpenGui;
                                }
                            });
                            PostMessageW(hwnd, WM_CLOSE, 0, 0);
                        }
                        ID_FORCE_RELEASE => {
                            TRAY_STATE.with(|cell| {
                                if let Some(st) = cell.borrow().as_ref() {
                                    let _ = st.action_tx.send(UiAction::ForceRelease);
                                }
                            });
                        }
                        ID_QUIT => {
                            TRAY_STATE.with(|cell| {
                                if let Some(st) = cell.borrow_mut().as_mut() {
                                    st.exit_reason = TrayExitReason::Quit;
                                }
                            });
                            PostMessageW(hwnd, WM_CLOSE, 0, 0);
                        }
                        _ => {}
                    }
                }
                return 0;
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Run an ultra-lightweight native Win32 System Tray message loop (zero OpenGL / zero GPU RAM).
pub fn run_tray_loop(action_tx: mpsc::UnboundedSender<UiAction>) -> TrayExitReason {
    TRAY_STATE.with(|cell| {
        *cell.borrow_mut() = Some(TrayState {
            action_tx,
            exit_reason: TrayExitReason::Quit,
        });
    });

    let class_w: Vec<u16> = TRAY_CLASS_NAME.encode_utf16().collect();
    let hinst = unsafe { GetModuleHandleW(null_mut()) };
    let mut wc: WNDCLASSEXW = unsafe { std::mem::zeroed() };
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(tray_wnd_proc);
    wc.hInstance = hinst;
    wc.lpszClassName = class_w.as_ptr();

    let hwnd = unsafe {
        RegisterClassExW(&wc);
        CreateWindowExW(
            0,
            class_w.as_ptr(),
            class_w.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        )
    };
    if hwnd.is_null() {
        return TrayExitReason::Quit;
    }

    let (hicon, own_icon) = create_brand_icon();
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_ICON;
    nid.hIcon = hicon;

    let tip = "LAN Flow — Background mode (Click to open)";
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *dst = src;
    }

    unsafe {
        Shell_NotifyIconW(NIM_ADD, &nid);
    }

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let res = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if res <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &nid);
        if own_icon && !hicon.is_null() {
            DestroyIcon(hicon);
        }
    }

    let reason = TRAY_STATE.with(|cell| {
        cell.borrow_mut()
            .take()
            .map(|st| st.exit_reason)
            .unwrap_or(TrayExitReason::Quit)
    });
    reason
}
