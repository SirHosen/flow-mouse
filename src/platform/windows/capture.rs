use crate::config::Edge;
use crate::keymap::{
    is_emergency_release, win_to_evdev, win_vk_to_modifier_evdev, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE,
    BTN_RIGHT, BTN_SIDE,
};
use crate::platform::windows::emulate::{
    virtual_screen_bounds, WindowsEmulator, INJECTED_EXTRA_INFO,
};
use crate::platform::{PlatformCommand, PlatformEvent, PlatformHandle};
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_VSC_EX};
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT,
    RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEMOUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetMessageW, KillTimer, PeekMessageW, PostThreadMessageW, RegisterClassExW, SetCursor,
    SetCursorPos, SetLayeredWindowAttributes, SetTimer, SetWindowPos, SetWindowsHookExW,
    ShowWindow, TranslateMessage, UnhookWindowsHookEx, HC_ACTION, HHOOK, HWND_TOPMOST,
    KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLMHF_INJECTED, LWA_ALPHA, MSG,
    MSLLHOOKSTRUCT, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PM_NOREMOVE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, WHEEL_DELTA, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_INPUT, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POWERBROADCAST, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_USER, WM_XBUTTONDOWN, WM_XBUTTONUP,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    XBUTTON1, XBUTTON2,
};

const WM_WAKE_CMD: u32 = WM_USER + 42;
const WM_CAPTURE_UI: u32 = WM_USER + 43;
const WM_REHOOK_AFTER_RESUME: u32 = WM_USER + 44;
const TRAP_SIZE: i32 = 64;

struct WinHookState {
    event_tx: mpsc::UnboundedSender<PlatformEvent>,
    thread_id: u32,
    hmod: HINSTANCE,
    trap_hwnd: HWND,
    mouse_hook: HHOOK,
    kb_hook: HHOOK,
    raw_input_registered: bool,
    saw_raw_mouse_move: bool,
    using_raw_input: bool,
    trap_ready: bool,
    active_edges: Vec<Edge>,
    capturing_edge: Option<Edge>,
    kb_only_capture: bool,
    kb_only_origin: POINT,
    capture_center: POINT,
    capture_entry_pos: f32,
    capture_started_at: Instant,
    last_warp_at: Instant,
    captured_keys: HashSet<u32>,
    last_release_at: Instant,
    emulator: WindowsEmulator,
}

impl WinHookState {
    fn new(
        event_tx: mpsc::UnboundedSender<PlatformEvent>,
        thread_id: u32,
        hmod: HINSTANCE,
        trap_hwnd: HWND,
        mouse_hook: HHOOK,
        raw_input_registered: bool,
    ) -> Self {
        let past = Instant::now() - Duration::from_secs(5);
        Self {
            event_tx,
            thread_id,
            hmod,
            trap_hwnd,
            mouse_hook,
            kb_hook: null_mut(),
            raw_input_registered,
            saw_raw_mouse_move: false,
            using_raw_input: false,
            trap_ready: false,
            active_edges: Vec::new(),
            capturing_edge: None,
            kb_only_capture: false,
            kb_only_origin: POINT { x: 0, y: 0 },
            capture_center: POINT { x: 0, y: 0 },
            capture_entry_pos: 0.5,
            capture_started_at: past,
            last_warp_at: past,
            captured_keys: HashSet::new(),
            last_release_at: past,
            emulator: WindowsEmulator::new(),
        }
    }

    /// Always install a fresh WH_KEYBOARD_LL when entering capture (full or split-keyboard)
    /// so Windows LowLevelHooksTimeout / UAC / sleep-wake can NEVER leave the keyboard hook
    /// silently dead while mouse capture continues working.
    fn install_fresh_kb_hook(&mut self) {
        if !self.kb_hook.is_null() {
            unsafe {
                UnhookWindowsHookEx(self.kb_hook);
            }
            self.kb_hook = null_mut();
        }
        self.kb_hook =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), self.hmod, 0) };
    }

    fn remove_kb_hook(&mut self) {
        if !self.kb_hook.is_null() {
            unsafe {
                UnhookWindowsHookEx(self.kb_hook);
            }
            self.kb_hook = null_mut();
        }
    }

    fn reinstall_hooks_after_resume(&mut self) {
        if !self.mouse_hook.is_null() {
            unsafe {
                UnhookWindowsHookEx(self.mouse_hook);
            }
            self.mouse_hook = null_mut();
        }
        self.mouse_hook =
            unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), self.hmod, 0) };
        self.raw_input_registered = register_raw_mouse(self.trap_hwnd);
        if self.capturing_edge.is_some() || self.kb_only_capture {
            self.install_fresh_kb_hook();
        }
    }

    fn begin_kb_only_capture(&mut self) {
        if self.capturing_edge.is_some() {
            return;
        }
        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut pt);
        }
        self.kb_only_origin = pt;
        self.kb_only_capture = true;
        self.captured_keys.clear();
        self.install_fresh_kb_hook();
    }

    fn end_kb_only_capture(&mut self) {
        if self.kb_only_capture {
            self.kb_only_capture = false;
            self.captured_keys.clear();
            if self.capturing_edge.is_none() && self.thread_id != 0 {
                unsafe {
                    PostThreadMessageW(self.thread_id, WM_CAPTURE_UI, 0, 0);
                }
            }
        }
    }

    fn cleanup_hooks(&mut self) {
        self.remove_kb_hook();
        if !self.mouse_hook.is_null() {
            unsafe {
                UnhookWindowsHookEx(self.mouse_hook);
            }
            self.mouse_hook = null_mut();
        }
    }

    fn show_trap(&mut self) {
        self.last_warp_at = Instant::now();
        let vs = virtual_screen_bounds();
        if !self.trap_hwnd.is_null() {
            // Clamp the 64x64 invisible cursor-hiding window inside the virtual screen so it
            // cleanly covers capture_center even right on the screen edge (no center flash!).
            let max_x = (vs.x + vs.w - TRAP_SIZE).max(vs.x);
            let max_y = (vs.y + vs.h - TRAP_SIZE).max(vs.y);
            let wx = (self.capture_center.x - TRAP_SIZE / 2).clamp(vs.x, max_x);
            let wy = (self.capture_center.y - TRAP_SIZE / 2).clamp(vs.y, max_y);
            unsafe {
                // Show trap_hwnd BEFORE SetCursorPos so WM_SETCURSOR -> SetCursor(NULL) hides
                // the cursor immediately with zero visible blink or jump!
                SetWindowPos(
                    self.trap_hwnd,
                    HWND_TOPMOST,
                    wx,
                    wy,
                    TRAP_SIZE,
                    TRAP_SIZE,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                SetCursorPos(self.capture_center.x, self.capture_center.y);
            }
        } else {
            unsafe {
                SetCursorPos(self.capture_center.x, self.capture_center.y);
            }
        }
        self.trap_ready = true;
    }

    fn hide_trap(&self) {
        if !self.trap_hwnd.is_null() {
            unsafe {
                ShowWindow(self.trap_hwnd, SW_HIDE);
            }
        }
    }

    fn release_capture(&mut self, edge: Edge, exit_pos: Option<f32>, nudge: bool) {
        if self.capturing_edge.take().is_some() {
            self.using_raw_input = false;
            self.trap_ready = false;
            self.captured_keys.clear();
            self.last_release_at = Instant::now();
            self.hide_trap();
            if self.thread_id != 0 {
                unsafe {
                    PostThreadMessageW(self.thread_id, WM_CAPTURE_UI, 0, 0);
                }
            }
            if nudge {
                let vs = virtual_screen_bounds();
                let p = exit_pos.unwrap_or(self.capture_entry_pos).clamp(0.0, 1.0) as f64;
                let (nx, ny) = match edge {
                    Edge::Left => (vs.x + 14, vs.y + (p * (vs.h - 1) as f64).round() as i32),
                    Edge::Right => (
                        vs.x + vs.w - 15,
                        vs.y + (p * (vs.h - 1) as f64).round() as i32,
                    ),
                    Edge::Top => (vs.x + (p * (vs.w - 1) as f64).round() as i32, vs.y + 14),
                    Edge::Bottom => (
                        vs.x + (p * (vs.w - 1) as f64).round() as i32,
                        vs.y + vs.h - 15,
                    ),
                };
                unsafe {
                    SetCursorPos(nx, ny);
                }
            }
        }
    }
}

thread_local! {
    static HOOK_STATE: RefCell<Option<WinHookState>> = const { RefCell::new(None) };
}

/// Topmost nearly-invisible window (alpha=1/255) that:
/// 1. Hides the Windows cursor right at the exit edge via `WM_SETCURSOR -> SetCursor(NULL)`
///    without ever mutating system cursors or flashing the cursor to the center of the screen.
/// 2. Receives unaccelerated hardware mouse deltas via `WM_INPUT` (Raw Input `RIDEV_INPUTSINK`)
///    for silky-smooth, zero-stutter remote pointer motion.
unsafe extern "system" fn trap_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_SETCURSOR {
        SetCursor(null_mut());
        return 1;
    }
    if msg == WM_POWERBROADCAST {
        let ev = wparam as u32;
        if ev == PBT_APMRESUMEAUTOMATIC || ev == PBT_APMRESUMESUSPEND {
            HOOK_STATE.with(|cell| {
                if let Some(st) = cell.borrow().as_ref() {
                    if st.thread_id != 0 {
                        unsafe {
                            PostThreadMessageW(st.thread_id, WM_REHOOK_AFTER_RESUME, 0, 0);
                        }
                    }
                }
            });
        }
        return 1;
    }
    if msg == WM_INPUT {
        let need_read = HOOK_STATE.with(|cell| {
            cell.borrow().as_ref().is_some_and(|st| {
                !st.saw_raw_mouse_move
                    || (st.capturing_edge.is_some() && st.using_raw_input && !st.emulator.active)
            })
        });
        if need_read {
            let mut size: u32 = 0;
            let hdr_size = size_of::<RAWINPUTHEADER>() as u32;
            let hraw = lparam as HRAWINPUT;
            let res = GetRawInputData(hraw, RID_INPUT, null_mut(), &mut size, hdr_size);
            if res == 0 && size > 0 && (size as usize) <= size_of::<RAWINPUT>() {
                let mut raw: RAWINPUT = std::mem::zeroed();
                let read = GetRawInputData(
                    hraw,
                    RID_INPUT,
                    &mut raw as *mut RAWINPUT as *mut c_void,
                    &mut size,
                    hdr_size,
                );
                if read != u32::MAX && raw.header.dwType == RIM_TYPEMOUSE {
                    let mouse = raw.data.mouse;
                    if (mouse.usFlags & MOUSE_MOVE_ABSOLUTE) == 0
                        && mouse.ulExtraInformation != (INJECTED_EXTRA_INFO as u32)
                        && (mouse.lLastX != 0 || mouse.lLastY != 0)
                    {
                        HOOK_STATE.with(|cell| {
                            if let Some(st) = cell.borrow_mut().as_mut() {
                                st.saw_raw_mouse_move = true;
                                if st.capturing_edge.is_some()
                                    && st.using_raw_input
                                    && !st.emulator.active
                                {
                                    let _ = st.event_tx.send(PlatformEvent::MouseMove {
                                        dx: mouse.lLastX as f64,
                                        dy: mouse.lLastY as f64,
                                    });
                                }
                            }
                        });
                    }
                }
            }
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn register_raw_mouse(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01, // HID_USAGE_PAGE_GENERIC
        usUsage: 0x02,     // HID_USAGE_GENERIC_MOUSE
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    };
    unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
}

fn create_cursor_trap_window() -> HWND {
    let class_name: Vec<u16> = "LanFlowCursorTrap\0".encode_utf16().collect();
    let hinst = unsafe { GetModuleHandleW(null_mut()) };
    let mut wc: WNDCLASSEXW = unsafe { std::mem::zeroed() };
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(trap_wnd_proc);
    wc.hInstance = hinst;
    wc.lpszClassName = class_name.as_ptr();
    unsafe {
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name.as_ptr(),
            class_name.as_ptr(),
            WS_POPUP,
            0,
            0,
            TRAP_SIZE,
            TRAP_SIZE,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if !hwnd.is_null() {
            // Alpha = 1/255: invisible to the eye, yet Windows still routes WM_SETCURSOR to it.
            SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
            ShowWindow(hwnd, SW_HIDE);
        }
        hwnd
    }
}

unsafe extern "system" fn mouse_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code == HC_ACTION as i32 && lparam != 0 {
        let ms = &*(lparam as *const MSLLHOOKSTRUCT);
        // Never intercept our own injected SendInput events.
        if (ms.flags & LLMHF_INJECTED) != 0 || ms.dwExtraInfo == INJECTED_EXTRA_INFO {
            return CallNextHookEx(null_mut(), code, wparam, lparam);
        }

        let swallow = HOOK_STATE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let Some(st) = opt.as_mut() else {
                return false;
            };

            if st.emulator.active {
                return false;
            }

            let msg = wparam as u32;
            if st.capturing_edge.is_none() {
                // If in Split Keyboard mode (Windows keyboard following Linux cursor), any
                // deliberate local mouse movement (>16px) or click immediately returns the
                // Windows keyboard back to Windows locally.
                if st.kb_only_capture {
                    let local_mouse_activity = matches!(
                        msg,
                        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
                    ) || (msg == WM_MOUSEMOVE
                        && ((ms.pt.x - st.kb_only_origin.x).abs() > 16
                            || (ms.pt.y - st.kb_only_origin.y).abs() > 16));
                    if local_mouse_activity {
                        st.end_kb_only_capture();
                        let _ = st.event_tx.send(PlatformEvent::KeyboardCaptureReleased);
                    }
                }
                // Idle: check if cursor hit any active peer edge.
                if msg == WM_MOUSEMOVE
                    && !st.active_edges.is_empty()
                    && st.last_release_at.elapsed() >= Duration::from_millis(200)
                {
                    let vs = virtual_screen_bounds();
                    let hit = st.active_edges.iter().copied().find(|&edge| match edge {
                        Edge::Left => ms.pt.x <= vs.x + 1,
                        Edge::Right => ms.pt.x >= vs.x + vs.w - 2,
                        Edge::Top => ms.pt.y <= vs.y + 1,
                        Edge::Bottom => ms.pt.y >= vs.y + vs.h - 2,
                    });
                    if let Some(edge) = hit {
                        let pos = match edge {
                            Edge::Left | Edge::Right => {
                                ((ms.pt.y - vs.y) as f32 / vs.h.max(1) as f32).clamp(0.0, 1.0)
                            }
                            Edge::Top | Edge::Bottom => {
                                ((ms.pt.x - vs.x) as f32 / vs.w.max(1) as f32).clamp(0.0, 1.0)
                            }
                        };
                        let use_raw = st.raw_input_registered && st.saw_raw_mouse_move;
                        let anchor = if use_raw {
                            // Keep cursor parked right where it exited the screen edge so it
                            // NEVER jumps or flashes to the center of the monitor!
                            let mut cur = ms.pt;
                            unsafe {
                                GetCursorPos(&mut cur);
                            }
                            POINT {
                                x: cur.x.clamp(vs.x, vs.x + vs.w - 1),
                                y: cur.y.clamp(vs.y, vs.y + vs.h - 1),
                            }
                        } else {
                            POINT {
                                x: vs.x + vs.w / 2,
                                y: vs.y + vs.h / 2,
                            }
                        };
                        st.capture_center = anchor;
                        st.capture_entry_pos = pos;
                        st.using_raw_input = use_raw;
                        st.trap_ready = false;
                        let now = Instant::now();
                        st.capture_started_at = now;
                        st.last_warp_at = now;
                        st.capturing_edge = Some(edge);
                        st.captured_keys.clear();
                        // Never call SetCursorPos before trap_hwnd is visible — WM_CAPTURE_UI
                        // shows trap_hwnd FIRST and then confirms the cursor inside it cleanly.
                        if st.thread_id != 0 {
                            unsafe {
                                PostThreadMessageW(st.thread_id, WM_CAPTURE_UI, 1, 0);
                            }
                        }
                        let _ = st
                            .event_tx
                            .send(PlatformEvent::CaptureStarted { edge, pos });
                        return true;
                    }
                }
                return false;
            }

            // Actively capturing: forward relative motion and swallow!
            match msg {
                WM_MOUSEMOVE => {
                    // When Raw Input is active, WM_INPUT delivers pure hardware mouse deltas;
                    // WH_MOUSE_LL simply freezes the cursor invisibly at the exit edge.
                    if st.using_raw_input || !st.trap_ready {
                        return true;
                    }
                    // Fallback for devices that don't emit WM_INPUT (e.g. RDP/pen):
                    let mut cur = st.capture_center;
                    unsafe {
                        GetCursorPos(&mut cur);
                    }
                    let dx = (ms.pt.x - cur.x) as f64;
                    let dy = (ms.pt.y - cur.y) as f64;
                    if (cur.x - st.capture_center.x).abs() > 2
                        || (cur.y - st.capture_center.y).abs() > 2
                    {
                        st.last_warp_at = Instant::now();
                        unsafe {
                            SetCursorPos(st.capture_center.x, st.capture_center.y);
                        }
                    }
                    if (st.capture_started_at.elapsed() < Duration::from_millis(80)
                        || st.last_warp_at.elapsed() < Duration::from_millis(60))
                        && (dx.abs() > 250.0 || dy.abs() > 250.0)
                    {
                        return true;
                    }
                    if dx != 0.0 || dy != 0.0 {
                        let _ = st.event_tx.send(PlatformEvent::MouseMove { dx, dy });
                    }
                    true
                }
                WM_LBUTTONDOWN => {
                    let _ = st.event_tx.send(PlatformEvent::MouseButton {
                        button: BTN_LEFT,
                        pressed: true,
                    });
                    true
                }
                WM_LBUTTONUP => {
                    let _ = st.event_tx.send(PlatformEvent::MouseButton {
                        button: BTN_LEFT,
                        pressed: false,
                    });
                    true
                }
                WM_RBUTTONDOWN => {
                    let _ = st.event_tx.send(PlatformEvent::MouseButton {
                        button: BTN_RIGHT,
                        pressed: true,
                    });
                    true
                }
                WM_RBUTTONUP => {
                    let _ = st.event_tx.send(PlatformEvent::MouseButton {
                        button: BTN_RIGHT,
                        pressed: false,
                    });
                    true
                }
                WM_MBUTTONDOWN => {
                    let _ = st.event_tx.send(PlatformEvent::MouseButton {
                        button: BTN_MIDDLE,
                        pressed: true,
                    });
                    true
                }
                WM_MBUTTONUP => {
                    let _ = st.event_tx.send(PlatformEvent::MouseButton {
                        button: BTN_MIDDLE,
                        pressed: false,
                    });
                    true
                }
                WM_XBUTTONDOWN | WM_XBUTTONUP => {
                    let pressed = msg == WM_XBUTTONDOWN;
                    let xbtn = ((ms.mouseData >> 16) & 0xFFFF) as u16;
                    let button = if xbtn == XBUTTON1 {
                        BTN_SIDE
                    } else if xbtn == XBUTTON2 {
                        BTN_EXTRA
                    } else {
                        return true;
                    };
                    let _ = st
                        .event_tx
                        .send(PlatformEvent::MouseButton { button, pressed });
                    true
                }
                WM_MOUSEWHEEL => {
                    let delta = ((ms.mouseData >> 16) as i16) as f64 / WHEEL_DELTA as f64;
                    // Windows positive = up; normalize to Wayland convention (positive = down).
                    let _ = st
                        .event_tx
                        .send(PlatformEvent::MouseScroll { dx: 0.0, dy: -delta });
                    true
                }
                WM_MOUSEHWHEEL => {
                    let delta = ((ms.mouseData >> 16) as i16) as f64 / WHEEL_DELTA as f64;
                    let _ = st
                        .event_tx
                        .send(PlatformEvent::MouseScroll { dx: delta, dy: 0.0 });
                    true
                }
                _ => false,
            }
        });

        if swallow {
            return 1;
        }
    }
    CallNextHookEx(null_mut(), code, wparam, lparam)
}

fn resolve_win_key_evdev(scan: u16, vk: u32, extended: bool) -> Option<u32> {
    win_to_evdev(scan, extended)
        .or_else(|| win_vk_to_modifier_evdev(vk))
        .or_else(|| {
            // Fallback via MapVirtualKeyW for external USB/Bluetooth/60% keyboards that
            // occasionally emit scanCode=0 or non-standard extended bits.
            let vsc = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
            if vsc != 0 {
                let sc = (vsc & 0xFF) as u16;
                let hi = (vsc >> 8) & 0xFF;
                let ext = hi == 0xE0 || hi == 0xE1;
                win_to_evdev(sc, ext).or_else(|| win_to_evdev(sc, !ext))
            } else {
                None
            }
        })
        .or_else(|| {
            if scan != 0 {
                win_to_evdev(scan, !extended)
            } else {
                None
            }
        })
}

unsafe extern "system" fn keyboard_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code == HC_ACTION as i32 && lparam != 0 {
        let kb = &*(lparam as *const KBDLLHOOKSTRUCT);
        if (kb.flags & LLKHF_INJECTED) != 0 || kb.dwExtraInfo == INJECTED_EXTRA_INFO {
            return CallNextHookEx(null_mut(), code, wparam, lparam);
        }

        let swallow = HOOK_STATE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let Some(st) = opt.as_mut() else {
                return false;
            };
            let msg = wparam as u32;
            let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let released = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
            if !pressed && !released {
                return false;
            }

            let extended = (kb.flags & LLKHF_EXTENDED) != 0;
            let evdev = resolve_win_key_evdev(kb.scanCode as u16, kb.vkCode, extended);

            let full_edge = st.capturing_edge;
            if full_edge.is_none() && !st.kb_only_capture {
                if released {
                    if let Some(evdev) = evdev {
                        st.emulator.on_physical_key_up(evdev);
                    }
                }
                return false;
            }

            if let Some(evdev) = evdev {
                if pressed {
                    st.captured_keys.insert(evdev);
                    if is_emergency_release(&st.captured_keys) {
                        if let Some(edge) = full_edge {
                            st.release_capture(edge, None, true);
                        } else {
                            st.end_kb_only_capture();
                        }
                        let _ = st.event_tx.send(PlatformEvent::EmergencyRelease);
                        return true;
                    }
                    let _ = st.event_tx.send(PlatformEvent::Key { evdev, pressed: true });
                    return true;
                }
                // Only swallow & forward KEYUP for keys pressed during capture; if a key was
                // pressed on Windows BEFORE entering capture, let Windows see its KEYUP so
                // Win/Ctrl/Alt/Shift never get stuck down locally!
                if st.captured_keys.remove(&evdev) {
                    let _ = st.event_tx.send(PlatformEvent::Key {
                        evdev,
                        pressed: false,
                    });
                    return true;
                }
                return false;
            }
            // Never swallow an unmapped KEYUP.
            pressed
        });

        if swallow {
            return 1;
        }
    }
    CallNextHookEx(null_mut(), code, wparam, lparam)
}

fn process_commands(cmd_rx: &mut mpsc::UnboundedReceiver<PlatformCommand>) -> bool {
    let mut keep_running = true;
    while let Ok(cmd) = cmd_rx.try_recv() {
        HOOK_STATE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let Some(st) = opt.as_mut() else {
                return;
            };
            match cmd {
                PlatformCommand::SetActiveEdges(edges) => {
                    if let Some(cap_edge) = st.capturing_edge {
                        if !edges.contains(&cap_edge) {
                            st.release_capture(cap_edge, None, true);
                        }
                    }
                    st.active_edges = edges;
                }
                PlatformCommand::ReleaseCapture { edge, pos } => {
                    st.release_capture(edge, pos, true);
                }
                PlatformCommand::BeginKeyboardCapture => {
                    st.begin_kb_only_capture();
                }
                PlatformCommand::EndKeyboardCapture => {
                    st.end_kb_only_capture();
                }
                PlatformCommand::BeginEmulation { entry_edge, pos } => {
                    st.end_kb_only_capture();
                    st.emulator.begin(entry_edge, pos);
                }
                PlatformCommand::EndEmulation => {
                    st.emulator.end();
                }
                PlatformCommand::EmulateMouseMove { dx, dy } => {
                    if let Some(pos) = st.emulator.mouse_move(dx, dy) {
                        let _ = st
                            .event_tx
                            .send(PlatformEvent::EmulationEdgeLeave { pos });
                    }
                }
                PlatformCommand::EmulateMouseButton { button, pressed } => {
                    st.emulator.mouse_button(button, pressed);
                }
                PlatformCommand::EmulateMouseScroll { dx, dy } => {
                    st.emulator.mouse_scroll(dx, dy);
                }
                PlatformCommand::EmulateKey { evdev, pressed } => {
                    st.emulator.key(evdev, pressed);
                }
                PlatformCommand::ReleaseAllEmulated { force_modifiers } => {
                    st.emulator.release_all(force_modifiers);
                }
                PlatformCommand::Shutdown => {
                    if let Some(e) = st.capturing_edge {
                        st.release_capture(e, None, false);
                    }
                    st.end_kb_only_capture();
                    st.hide_trap();
                    st.emulator.release_all(true);
                    keep_running = false;
                }
            }
        });
    }
    keep_running
}

pub fn spawn_windows_backend() -> PlatformHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<PlatformCommand>();
    let (event_tx, event_rx) = mpsc::unbounded_channel::<PlatformEvent>();

    let thread_id = Arc::new(AtomicU32::new(0));
    let tid_clone = thread_id.clone();

    std::thread::Builder::new()
        .name("lan-flow-win32".into())
        .spawn(move || {
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            // Force Windows to create this thread's message queue before publishing thread_id.
            unsafe {
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
            }
            let tid = unsafe { GetCurrentThreadId() };
            thread_id.store(tid, Ordering::SeqCst);

            let trap_hwnd = create_cursor_trap_window();
            let raw_ok = register_raw_mouse(trap_hwnd);
            let hmod = unsafe { GetModuleHandleW(std::ptr::null()) };
            let mouse_hook: HHOOK =
                unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), hmod, 0) };

            HOOK_STATE.with(|cell| {
                *cell.borrow_mut() = Some(WinHookState::new(
                    event_tx.clone(),
                    tid,
                    hmod,
                    trap_hwnd,
                    mouse_hook,
                    raw_ok,
                ));
            });

            let vs = virtual_screen_bounds();
            if mouse_hook.is_null() {
                let _ = event_tx.send(PlatformEvent::Error(
                    "Failed to install Windows input hooks (try running without elevation mismatch)"
                        .into(),
                ));
            } else {
                let mode_str = if raw_ok {
                    "Raw Input + SendInput"
                } else {
                    "LL hooks + SendInput"
                };
                let _ = event_tx.send(PlatformEvent::Status(format!(
                    "Windows input ready ({}x{}, {mode_str})",
                    vs.w, vs.h
                )));
            }

            // Periodic lightweight timer to retry any UIPI-blocked modifier KEYUP once
            // a system overlay (like Win+V Clipboard History or Start Menu) closes.
            let retry_timer = unsafe { SetTimer(null_mut(), 0, 120, None) };

            loop {
                let res = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
                if res <= 0 || msg.message == WM_QUIT {
                    break;
                }
                if msg.message == WM_WAKE_CMD {
                    if !process_commands(&mut cmd_rx) {
                        break;
                    }
                } else if msg.message == WM_CAPTURE_UI {
                    HOOK_STATE.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            if msg.wParam == 1 && st.capturing_edge.is_some() {
                                st.show_trap();
                                st.install_fresh_kb_hook();
                            } else {
                                st.hide_trap();
                                if st.capturing_edge.is_none() && !st.kb_only_capture {
                                    st.remove_kb_hook();
                                }
                            }
                        }
                    });
                } else if msg.message == WM_REHOOK_AFTER_RESUME {
                    HOOK_STATE.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            st.reinstall_hooks_after_resume();
                        }
                    });
                } else if msg.message == WM_TIMER {
                    HOOK_STATE.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            if st.emulator.has_pending_releases() {
                                st.emulator.flush_pending_releases();
                            }
                        }
                    });
                } else {
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if !process_commands(&mut cmd_rx) {
                    break;
                }
            }

            if retry_timer != 0 {
                unsafe { KillTimer(null_mut(), retry_timer) };
            }

            HOOK_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.cleanup_hooks();
                }
                *cell.borrow_mut() = None;
            });
            if !trap_hwnd.is_null() {
                unsafe { DestroyWindow(trap_hwnd) };
            }
        })
        .expect("failed to spawn windows backend thread");

    PlatformHandle {
        cmd_tx,
        event_rx,
        wake_fn: Box::new(move || {
            let tid = tid_clone.load(Ordering::SeqCst);
            if tid != 0 {
                unsafe {
                    PostThreadMessageW(tid, WM_WAKE_CMD, 0, 0);
                }
            }
        }),
    }
}
