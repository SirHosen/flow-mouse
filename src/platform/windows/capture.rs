use crate::config::Edge;
use crate::keymap::{
    is_emergency_release, win_to_evdev, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
};
use crate::platform::windows::emulate::{
    virtual_screen_bounds, WindowsEmulator, INJECTED_EXTRA_INFO,
};
use crate::platform::{PlatformCommand, PlatformEvent, PlatformHandle};
use std::cell::RefCell;
use std::collections::HashSet;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW, SetCursorPos,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_EXTENDED, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, WHEEL_DELTA,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER, WM_XBUTTONDOWN,
    WM_XBUTTONUP, XBUTTON1, XBUTTON2,
};

const WM_WAKE_CMD: u32 = WM_USER + 42;
const WM_WARP_CENTER: u32 = WM_USER + 43;

struct WinHookState {
    event_tx: mpsc::UnboundedSender<PlatformEvent>,
    thread_id: u32,
    active_edges: Vec<Edge>,
    capturing_edge: Option<Edge>,
    capture_center: POINT,
    captured_keys: HashSet<u32>,
    last_release_at: Instant,
    emulator: WindowsEmulator,
}

impl WinHookState {
    fn new(event_tx: mpsc::UnboundedSender<PlatformEvent>, thread_id: u32) -> Self {
        Self {
            event_tx,
            thread_id,
            active_edges: Vec::new(),
            capturing_edge: None,
            capture_center: POINT { x: 0, y: 0 },
            captured_keys: HashSet::new(),
            last_release_at: Instant::now() - Duration::from_secs(5),
            emulator: WindowsEmulator::new(),
        }
    }

    fn release_capture(&mut self, edge: Edge, nudge: bool) {
        if self.capturing_edge.take().is_some() {
            self.captured_keys.clear();
            self.last_release_at = Instant::now();
            if nudge {
                let vs = virtual_screen_bounds();
                let (nx, ny) = match edge {
                    Edge::Left => (vs.x + 14, self.capture_center.y),
                    Edge::Right => (vs.x + vs.w - 15, self.capture_center.y),
                    Edge::Top => (self.capture_center.x, vs.y + 14),
                    Edge::Bottom => (self.capture_center.x, vs.y + vs.h - 15),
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
                        let center = POINT {
                            x: vs.x + vs.w / 2,
                            y: vs.y + vs.h / 2,
                        };
                        st.capture_center = center;
                        st.capturing_edge = Some(edge);
                        st.captured_keys.clear();
                        unsafe {
                            SetCursorPos(center.x, center.y);
                            if st.thread_id != 0 {
                                PostThreadMessageW(st.thread_id, WM_WARP_CENTER, 0, 0);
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

            // Actively capturing: forward and swallow!
            match msg {
                WM_MOUSEMOVE => {
                    let dx = (ms.pt.x - st.capture_center.x) as f64;
                    let dy = (ms.pt.y - st.capture_center.y) as f64;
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
            let Some(edge) = st.capturing_edge else {
                return false;
            };

            let msg = wparam as u32;
            let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let released = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
            if !pressed && !released {
                return false;
            }

            let extended = (kb.flags & LLKHF_EXTENDED) != 0;
            if let Some(evdev) = win_to_evdev(kb.scanCode as u16, extended) {
                if pressed {
                    st.captured_keys.insert(evdev);
                    if is_emergency_release(&st.captured_keys) {
                        st.release_capture(edge, true);
                        let _ = st.event_tx.send(PlatformEvent::EmergencyRelease);
                        return true;
                    }
                } else {
                    st.captured_keys.remove(&evdev);
                }
                let _ = st.event_tx.send(PlatformEvent::Key { evdev, pressed });
            }
            true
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
                            st.release_capture(cap_edge, true);
                        }
                    }
                    st.active_edges = edges;
                }
                PlatformCommand::ReleaseCapture { edge } => {
                    st.release_capture(edge, true);
                }
                PlatformCommand::BeginEmulation { entry_edge, pos } => {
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
                PlatformCommand::ReleaseAllEmulated => {
                    st.emulator.release_all();
                }
                PlatformCommand::Shutdown => {
                    if let Some(e) = st.capturing_edge {
                        st.release_capture(e, false);
                    }
                    st.emulator.release_all();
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

            HOOK_STATE.with(|cell| {
                *cell.borrow_mut() = Some(WinHookState::new(event_tx.clone(), tid));
            });

            let hmod = unsafe { GetModuleHandleW(std::ptr::null()) };
            let mouse_hook: HHOOK =
                unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), hmod, 0) };
            let kb_hook: HHOOK =
                unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), hmod, 0) };

            let vs = virtual_screen_bounds();
            if mouse_hook.is_null() || kb_hook.is_null() {
                let _ = event_tx.send(PlatformEvent::Error(
                    "Failed to install Windows input hooks (try running without elevation mismatch)"
                        .into(),
                ));
            } else {
                let _ = event_tx.send(PlatformEvent::Status(format!(
                    "Windows input ready ({}x{}, SendInput + LL hooks)",
                    vs.w, vs.h
                )));
            }

            loop {
                let res = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
                if res <= 0 || msg.message == WM_QUIT {
                    break;
                }
                if msg.message == WM_WAKE_CMD {
                    if !process_commands(&mut cmd_rx) {
                        break;
                    }
                } else if msg.message == WM_WARP_CENTER {
                    HOOK_STATE.with(|cell| {
                        if let Some(st) = cell.borrow().as_ref() {
                            if st.capturing_edge.is_some() {
                                unsafe {
                                    SetCursorPos(st.capture_center.x, st.capture_center.y);
                                }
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

            if !mouse_hook.is_null() {
                unsafe { UnhookWindowsHookEx(mouse_hook) };
            }
            if !kb_hook.is_null() {
                unsafe { UnhookWindowsHookEx(kb_hook) };
            }
            HOOK_STATE.with(|cell| {
                *cell.borrow_mut() = None;
            });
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
