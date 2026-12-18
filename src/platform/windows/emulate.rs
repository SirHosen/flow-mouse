use crate::config::Edge;
use crate::keymap::{
    evdev_to_win, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
};
use std::collections::HashSet;
use std::mem::size_of;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SetCursorPos, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WHEEL_DELTA, XBUTTON1, XBUTTON2,
};

pub const INJECTED_EXTRA_INFO: usize = 0x4C46_4C57; // "LFLW"

#[derive(Debug, Clone, Copy)]
pub struct VirtualScreen {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub fn virtual_screen_bounds() -> VirtualScreen {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        VirtualScreen { x, y, w, h }
    }
}

pub struct WindowsEmulator {
    pub active: bool,
    entry_edge: Edge,
    started_at: Instant,
    rem_dx: f64,
    rem_dy: f64,
    pushback_accum: f64,
    pressed_keys: HashSet<u32>,
    pressed_buttons: HashSet<u32>,
}

impl WindowsEmulator {
    pub fn new() -> Self {
        Self {
            active: false,
            entry_edge: Edge::Left,
            started_at: Instant::now(),
            rem_dx: 0.0,
            rem_dy: 0.0,
            pushback_accum: 0.0,
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
        }
    }

    pub fn begin(&mut self, entry_edge: Edge, pos: f32) {
        let vs = virtual_screen_bounds();
        let p = pos.clamp(0.0, 1.0) as f64;
        let (x, y) = match entry_edge {
            Edge::Left => (vs.x + 4, vs.y + (p * (vs.h - 1) as f64).round() as i32),
            Edge::Right => (
                vs.x + vs.w - 5,
                vs.y + (p * (vs.h - 1) as f64).round() as i32,
            ),
            Edge::Top => (vs.x + (p * (vs.w - 1) as f64).round() as i32, vs.y + 4),
            Edge::Bottom => (
                vs.x + (p * (vs.w - 1) as f64).round() as i32,
                vs.y + vs.h - 5,
            ),
        };
        unsafe {
            SetCursorPos(x, y);
        }
        self.active = true;
        self.entry_edge = entry_edge;
        self.started_at = Instant::now();
        self.rem_dx = 0.0;
        self.rem_dy = 0.0;
        self.pushback_accum = 0.0;
    }

    pub fn end(&mut self) {
        self.active = false;
        self.release_all();
    }

    /// Emulate relative mouse movement. Returns `Some(normalized_pos)` if the cursor pushed
    /// back past the entry edge and control should return to the host.
    pub fn mouse_move(&mut self, dx: f64, dy: f64) -> Option<f32> {
        self.rem_dx += dx;
        self.rem_dy += dy;
        let ix = self.rem_dx.trunc() as i32;
        let iy = self.rem_dy.trunc() as i32;
        self.rem_dx -= ix as f64;
        self.rem_dy -= iy as f64;

        if ix != 0 || iy != 0 {
            send_mouse_input(MOUSEINPUT {
                dx: ix,
                dy: iy,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: INJECTED_EXTRA_INFO,
            });
        }

        if !self.active || self.started_at.elapsed() < Duration::from_millis(160) {
            return None;
        }

        let mut pt = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut pt) } == 0 {
            return None;
        }
        let vs = virtual_screen_bounds();
        let pushing_out = match self.entry_edge {
            Edge::Left => pt.x <= vs.x + 1 && dx < 0.0,
            Edge::Right => pt.x >= vs.x + vs.w - 2 && dx > 0.0,
            Edge::Top => pt.y <= vs.y + 1 && dy < 0.0,
            Edge::Bottom => pt.y >= vs.y + vs.h - 2 && dy > 0.0,
        };

        if pushing_out {
            self.pushback_accum += match self.entry_edge {
                Edge::Left | Edge::Right => dx.abs(),
                Edge::Top | Edge::Bottom => dy.abs(),
            };
            if self.pushback_accum >= 5.0 {
                let pos = match self.entry_edge {
                    Edge::Left | Edge::Right => {
                        ((pt.y - vs.y) as f32 / (vs.h.max(1)) as f32).clamp(0.0, 1.0)
                    }
                    Edge::Top | Edge::Bottom => {
                        ((pt.x - vs.x) as f32 / (vs.w.max(1)) as f32).clamp(0.0, 1.0)
                    }
                };
                self.active = false;
                self.pushback_accum = 0.0;
                self.release_all();
                return Some(pos);
            }
        } else {
            self.pushback_accum = 0.0;
        }

        None
    }

    pub fn mouse_button(&mut self, button: u32, pressed: bool) {
        if pressed {
            self.pressed_buttons.insert(button);
        } else {
            self.pressed_buttons.remove(&button);
        }
        let (flags, data) = match (button, pressed) {
            (BTN_LEFT, true) => (MOUSEEVENTF_LEFTDOWN, 0u32),
            (BTN_LEFT, false) => (MOUSEEVENTF_LEFTUP, 0u32),
            (BTN_RIGHT, true) => (MOUSEEVENTF_RIGHTDOWN, 0u32),
            (BTN_RIGHT, false) => (MOUSEEVENTF_RIGHTUP, 0u32),
            (BTN_MIDDLE, true) => (MOUSEEVENTF_MIDDLEDOWN, 0u32),
            (BTN_MIDDLE, false) => (MOUSEEVENTF_MIDDLEUP, 0u32),
            (BTN_SIDE, true) => (MOUSEEVENTF_XDOWN, XBUTTON1 as u32),
            (BTN_SIDE, false) => (MOUSEEVENTF_XUP, XBUTTON1 as u32),
            (BTN_EXTRA, true) => (MOUSEEVENTF_XDOWN, XBUTTON2 as u32),
            (BTN_EXTRA, false) => (MOUSEEVENTF_XUP, XBUTTON2 as u32),
            _ => return,
        };
        send_mouse_input(MOUSEINPUT {
            dx: 0,
            dy: 0,
            mouseData: data,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: INJECTED_EXTRA_INFO,
        });
    }

    pub fn mouse_scroll(&mut self, dx: f64, dy: f64) {
        if dy.abs() > 0.001 {
            // Wayland positive dy = down; Windows positive WHEEL_DELTA = up.
            let amount = (-dy * WHEEL_DELTA as f64).round() as i32;
            if amount != 0 {
                send_mouse_input(MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: amount as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: INJECTED_EXTRA_INFO,
                });
            }
        }
        if dx.abs() > 0.001 {
            let amount = (dx * WHEEL_DELTA as f64).round() as i32;
            if amount != 0 {
                send_mouse_input(MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: amount as u32,
                    dwFlags: MOUSEEVENTF_HWHEEL,
                    time: 0,
                    dwExtraInfo: INJECTED_EXTRA_INFO,
                });
            }
        }
    }

    pub fn key(&mut self, evdev: u32, pressed: bool) {
        let Some(sc) = evdev_to_win(evdev) else {
            return;
        };
        if pressed {
            self.pressed_keys.insert(evdev);
        } else {
            self.pressed_keys.remove(&evdev);
        }
        let mut flags = KEYEVENTF_SCANCODE;
        if sc.extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }
        send_key_input(KEYBDINPUT {
            wVk: 0,
            wScan: sc.code,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: INJECTED_EXTRA_INFO,
        });
    }

    pub fn release_all(&mut self) {
        let buttons: Vec<u32> = self.pressed_buttons.drain().collect();
        for b in buttons {
            self.mouse_button(b, false);
        }
        let keys: Vec<u32> = self.pressed_keys.drain().collect();
        for k in keys {
            self.key(k, false);
        }
    }
}

fn send_mouse_input(mi: MOUSEINPUT) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    };
    unsafe {
        SendInput(1, &input, size_of::<INPUT>() as i32);
    }
}

fn send_key_input(ki: KEYBDINPUT) {
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    };
    unsafe {
        SendInput(1, &input, size_of::<INPUT>() as i32);
    }
}
