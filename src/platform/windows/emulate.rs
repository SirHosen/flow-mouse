use crate::config::Edge;
use crate::keymap::{
    evdev_to_win, is_modifier_evdev, BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
    KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_RIGHTALT, KEY_RIGHTCTRL,
    KEY_RIGHTMETA, KEY_RIGHTSHIFT,
};
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SetCursorPos, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WHEEL_DELTA, XBUTTON1, XBUTTON2,
};

pub const INJECTED_EXTRA_INFO: usize = 0x4C46_4C57; // "LFLW"

const ALL_MODIFIER_EVDEVS: [u32; 8] = [
    KEY_LEFTMETA,
    KEY_RIGHTMETA,
    KEY_LEFTCTRL,
    KEY_RIGHTCTRL,
    KEY_LEFTALT,
    KEY_RIGHTALT,
    KEY_LEFTSHIFT,
    KEY_RIGHTSHIFT,
];

fn modifier_vk_info(evdev: u32) -> Option<(u16, u16, bool)> {
    match evdev {
        KEY_LEFTMETA => Some((VK_LWIN, 0x5B, true)),
        KEY_RIGHTMETA => Some((VK_RWIN, 0x5C, true)),
        KEY_LEFTCTRL => Some((VK_LCONTROL, 0x1D, false)),
        KEY_RIGHTCTRL => Some((VK_RCONTROL, 0x1D, true)),
        KEY_LEFTALT => Some((VK_LMENU, 0x38, false)),
        KEY_RIGHTALT => Some((VK_RMENU, 0x38, true)),
        KEY_LEFTSHIFT => Some((VK_LSHIFT, 0x2A, false)),
        KEY_RIGHTSHIFT => Some((VK_RSHIFT, 0x36, false)),
        _ => None,
    }
}

fn is_vk_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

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
    /// Modifiers injected down during emulation so we can verify Windows actually released them.
    injected_modifiers: HashSet<u32>,
    /// Key-ups rejected by UIPI (e.g. Win+V clipboard overlay / UAC) to retry automatically.
    pending_key_releases: HashMap<u32, Instant>,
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
            injected_modifiers: HashSet::new(),
            pending_key_releases: HashMap::new(),
        }
    }

    pub fn has_pending_releases(&self) -> bool {
        !self.pending_key_releases.is_empty()
    }

    pub fn on_physical_key_up(&mut self, evdev: u32) {
        self.pending_key_releases.remove(&evdev);
        self.injected_modifiers.remove(&evdev);
    }

    pub fn begin(&mut self, entry_edge: Edge, pos: f32) {
        self.flush_pending_releases();
        let vs = virtual_screen_bounds();
        let p = pos.clamp(0.0, 1.0) as f64;
        let (x, y) = match entry_edge {
            Edge::Left => (vs.x + 8, vs.y + (p * (vs.h - 1) as f64).round() as i32),
            Edge::Right => (
                vs.x + vs.w - 9,
                vs.y + (p * (vs.h - 1) as f64).round() as i32,
            ),
            Edge::Top => (vs.x + (p * (vs.w - 1) as f64).round() as i32, vs.y + 8),
            Edge::Bottom => (
                vs.x + (p * (vs.w - 1) as f64).round() as i32,
                vs.y + vs.h - 9,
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
        self.release_all(false);
    }

    /// Emulate relative mouse movement. Returns `Some(normalized_pos)` if the cursor pushed
    /// back past the entry edge and control should return to the host.
    pub fn mouse_move(&mut self, dx: f64, dy: f64) -> Option<f32> {
        if !self.pending_key_releases.is_empty() {
            self.flush_pending_releases();
        }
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
                self.release_all(false);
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
        if !self.pending_key_releases.is_empty() {
            self.flush_pending_releases();
        }
        if pressed {
            self.pending_key_releases.remove(&evdev);
            self.pressed_keys.insert(evdev);
            if modifier_vk_info(evdev).is_some() {
                self.injected_modifiers.insert(evdev);
            }
            let _ = inject_evdev_key(evdev, true);
        } else {
            self.pressed_keys.remove(&evdev);
            let sent = inject_evdev_key(evdev, false);
            let still_down = modifier_vk_info(evdev).is_some_and(|(vk, _, _)| is_vk_down(vk));
            if !sent || still_down {
                self.pending_key_releases
                    .entry(evdev)
                    .or_insert_with(Instant::now);
            } else {
                self.pending_key_releases.remove(&evdev);
                self.injected_modifiers.remove(&evdev);
            }
        }
    }

    pub fn flush_pending_releases(&mut self) {
        if self.pending_key_releases.is_empty() {
            return;
        }
        let now = Instant::now();
        let pending: Vec<(u32, Instant)> = self
            .pending_key_releases
            .iter()
            .map(|(&k, &t)| (k, t))
            .collect();
        for (evdev, started) in pending {
            if now.duration_since(started) > Duration::from_secs(15) {
                self.pending_key_releases.remove(&evdev);
                continue;
            }
            if let Some((vk, _, _)) = modifier_vk_info(evdev) {
                if !is_vk_down(vk) {
                    self.pending_key_releases.remove(&evdev);
                    self.injected_modifiers.remove(&evdev);
                    continue;
                }
            }
            let sent = inject_evdev_key(evdev, false);
            let still_down = modifier_vk_info(evdev).is_some_and(|(vk, _, _)| is_vk_down(vk));
            if sent && !still_down {
                self.pending_key_releases.remove(&evdev);
                self.injected_modifiers.remove(&evdev);
            }
        }
    }

    pub fn release_all(&mut self, force_modifiers: bool) {
        let buttons: Vec<u32> = self.pressed_buttons.drain().collect();
        for b in buttons {
            self.mouse_button(b, false);
        }
        // Release non-modifiers first, then modifiers, so Windows never sees a dangling combo.
        let mut non_mods = Vec::new();
        let mut mods = Vec::new();
        for k in self.pressed_keys.drain() {
            if is_modifier_evdev(k) {
                mods.push(k);
            } else {
                non_mods.push(k);
            }
        }
        for k in non_mods.into_iter().chain(mods) {
            let sent = inject_evdev_key(k, false);
            let still_down = modifier_vk_info(k).is_some_and(|(vk, _, _)| is_vk_down(vk));
            if !sent || still_down {
                self.pending_key_releases
                    .entry(k)
                    .or_insert_with(Instant::now);
            } else {
                self.pending_key_releases.remove(&k);
                self.injected_modifiers.remove(&k);
            }
        }

        // Verify Windows didn't leave any injected modifier (especially VK_LWIN) stuck down.
        let check_mods: Vec<u32> = if force_modifiers {
            ALL_MODIFIER_EVDEVS.to_vec()
        } else {
            self.injected_modifiers.iter().copied().collect()
        };
        for m in check_mods {
            if let Some((vk, _, _)) = modifier_vk_info(m) {
                if is_vk_down(vk) {
                    let sent = inject_evdev_key(m, false);
                    if !sent || is_vk_down(vk) {
                        self.pending_key_releases
                            .entry(m)
                            .or_insert_with(Instant::now);
                    } else {
                        self.pending_key_releases.remove(&m);
                        self.injected_modifiers.remove(&m);
                    }
                } else {
                    self.pending_key_releases.remove(&m);
                    self.injected_modifiers.remove(&m);
                }
            }
        }

        self.flush_pending_releases();
    }
}

fn inject_evdev_key(evdev: u32, pressed: bool) -> bool {
    if let Some((vk, scan, extended)) = modifier_vk_info(evdev) {
        // Explicit wVk + wScan for modifiers guarantees Windows updates VK_LWIN/VK_RWIN/etc.
        // reliably in its shell hotkey and async key state tables.
        let mut flags = 0u32;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }
        return send_key_input(KEYBDINPUT {
            wVk: vk,
            wScan: scan,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: INJECTED_EXTRA_INFO,
        });
    }

    let Some(sc) = evdev_to_win(evdev) else {
        return true;
    };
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
    })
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

fn send_key_input(ki: KEYBDINPUT) -> bool {
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    };
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) > 0 }
}
