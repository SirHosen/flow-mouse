//! Bidirectional keycode mapping between Linux evdev keycodes and
//! Windows PS/2 Set-1 hardware scancodes (with extended `0xE0` flag).

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WinScancode {
    pub code: u16,
    pub extended: bool,
}

#[allow(dead_code)]
impl WinScancode {
    pub const fn std(code: u16) -> Self {
        Self {
            code,
            extended: false,
        }
    }

    pub const fn ext(code: u16) -> Self {
        Self {
            code,
            extended: true,
        }
    }
}

// Common Linux evdev keycodes used across platform backends (e.g. emergency release & modifiers).
pub const KEY_BACKSPACE: u32 = 14;
pub const KEY_LEFTCTRL: u32 = 29;
pub const KEY_LEFTSHIFT: u32 = 42;
pub const KEY_RIGHTSHIFT: u32 = 54;
pub const KEY_LEFTALT: u32 = 56;
#[allow(dead_code)]
pub const KEY_CAPSLOCK: u32 = 58;
#[allow(dead_code)]
pub const KEY_NUMLOCK: u32 = 69;
pub const KEY_F12: u32 = 88;
pub const KEY_RIGHTCTRL: u32 = 97;
pub const KEY_RIGHTALT: u32 = 100;
pub const KEY_LEFTMETA: u32 = 125;
pub const KEY_RIGHTMETA: u32 = 126;

// Linux evdev mouse buttons (used by Windows SendInput & LL mouse hook)
#[allow(dead_code)]
pub const BTN_LEFT: u32 = 0x110;   // 272
#[allow(dead_code)]
pub const BTN_RIGHT: u32 = 0x111;  // 273
#[allow(dead_code)]
pub const BTN_MIDDLE: u32 = 0x112; // 274
#[allow(dead_code)]
pub const BTN_SIDE: u32 = 0x113;   // 275 (Back / XBUTTON1)
#[allow(dead_code)]
pub const BTN_EXTRA: u32 = 0x114;  // 276 (Forward / XBUTTON2)

/// Table of `(linux_evdev, win_scancode, extended)` entries.
#[allow(dead_code)]
const KEY_MAP: &[(u32, u16, bool)] = &[
    (1, 0x01, false),   // ESC
    (2, 0x02, false),   // 1
    (3, 0x03, false),   // 2
    (4, 0x04, false),   // 3
    (5, 0x05, false),   // 4
    (6, 0x06, false),   // 5
    (7, 0x07, false),   // 6
    (8, 0x08, false),   // 7
    (9, 0x09, false),   // 8
    (10, 0x0A, false),  // 9
    (11, 0x0B, false),  // 0
    (12, 0x0C, false),  // MINUS
    (13, 0x0D, false),  // EQUAL
    (14, 0x0E, false),  // BACKSPACE
    (15, 0x0F, false),  // TAB
    (16, 0x10, false),  // Q
    (17, 0x11, false),  // W
    (18, 0x12, false),  // E
    (19, 0x13, false),  // R
    (20, 0x14, false),  // T
    (21, 0x15, false),  // Y
    (22, 0x16, false),  // U
    (23, 0x17, false),  // I
    (24, 0x18, false),  // O
    (25, 0x19, false),  // P
    (26, 0x1A, false),  // LEFTBRACE
    (27, 0x1B, false),  // RIGHTBRACE
    (28, 0x1C, false),  // ENTER
    (29, 0x1D, false),  // LEFTCTRL
    (30, 0x1E, false),  // A
    (31, 0x1F, false),  // S
    (32, 0x20, false),  // D
    (33, 0x21, false),  // F
    (34, 0x22, false),  // G
    (35, 0x23, false),  // H
    (36, 0x24, false),  // J
    (37, 0x25, false),  // K
    (38, 0x26, false),  // L
    (39, 0x27, false),  // SEMICOLON
    (40, 0x28, false),  // APOSTROPHE
    (41, 0x29, false),  // GRAVE
    (42, 0x2A, false),  // LEFTSHIFT
    (43, 0x2B, false),  // BACKSLASH
    (44, 0x2C, false),  // Z
    (45, 0x2D, false),  // X
    (46, 0x2E, false),  // C
    (47, 0x2F, false),  // V
    (48, 0x30, false),  // B
    (49, 0x31, false),  // N
    (50, 0x32, false),  // M
    (51, 0x33, false),  // COMMA
    (52, 0x34, false),  // DOT
    (53, 0x35, false),  // SLASH
    (54, 0x36, false),  // RIGHTSHIFT
    (55, 0x37, false),  // KPASTERISK
    (56, 0x38, false),  // LEFTALT
    (57, 0x39, false),  // SPACE
    (58, 0x3A, false),  // CAPSLOCK
    (59, 0x3B, false),  // F1
    (60, 0x3C, false),  // F2
    (61, 0x3D, false),  // F3
    (62, 0x3E, false),  // F4
    (63, 0x3F, false),  // F5
    (64, 0x40, false),  // F6
    (65, 0x41, false),  // F7
    (66, 0x42, false),  // F8
    (67, 0x43, false),  // F9
    (68, 0x44, false),  // F10
    (69, 0x45, true),   // NUMLOCK (extended on Windows SendInput & LL hook)
    (70, 0x46, false),  // SCROLLLOCK
    (71, 0x47, false),  // KP7
    (72, 0x48, false),  // KP8
    (73, 0x49, false),  // KP9
    (74, 0x4A, false),  // KPMINUS
    (75, 0x4B, false),  // KP4
    (76, 0x4C, false),  // KP5
    (77, 0x4D, false),  // KP6
    (78, 0x4E, false),  // KPPLUS
    (79, 0x4F, false),  // KP1
    (80, 0x50, false),  // KP2
    (81, 0x51, false),  // KP3
    (82, 0x52, false),  // KP0
    (83, 0x53, false),  // KPDOT
    (86, 0x56, false),  // 102ND (ISO <>)
    (87, 0x57, false),  // F11
    (88, 0x58, false),  // F12
    (96, 0x1C, true),   // KPENTER
    (97, 0x1D, true),   // RIGHTCTRL
    (98, 0x35, true),   // KPSLASH
    (99, 0x37, true),   // SYSRQ / PrintScreen
    (100, 0x38, true),  // RIGHTALT
    (102, 0x47, true),  // HOME
    (103, 0x48, true),  // UP
    (104, 0x49, true),  // PAGEUP
    (105, 0x4B, true),  // LEFT
    (106, 0x4D, true),  // RIGHT
    (107, 0x4F, true),  // END
    (108, 0x50, true),  // DOWN
    (109, 0x51, true),  // PAGEDOWN
    (110, 0x52, true),  // INSERT
    (111, 0x53, true),  // DELETE
    (113, 0x20, true),  // MUTE
    (114, 0x2E, true),  // VOLUMEDOWN
    (115, 0x30, true),  // VOLUMEUP
    (119, 0x45, false), // PAUSE
    (125, 0x5B, true),  // LEFTMETA (Left Win)
    (126, 0x5C, true),  // RIGHTMETA (Right Win)
    (127, 0x5D, true),  // COMPOSE (Menu / Apps)
    (163, 0x19, true),  // NEXTSONG
    (164, 0x22, true),  // PLAYPAUSE
    (165, 0x10, true),  // PREVIOUSSONG
    (166, 0x24, true),  // STOPCD
    (183, 0x64, false), // F13
    (184, 0x65, false), // F14
    (185, 0x66, false), // F15
    (186, 0x67, false), // F16
    (187, 0x68, false), // F17
    (188, 0x69, false), // F18
    (189, 0x6A, false), // F19
    (190, 0x6B, false), // F20
    (191, 0x6C, false), // F21
    (192, 0x6D, false), // F22
    (193, 0x6E, false), // F23
    (194, 0x6F, false), // F24
];

#[allow(dead_code)]
pub fn evdev_to_win(evdev: u32) -> Option<WinScancode> {
    KEY_MAP
        .iter()
        .find(|&&(e, _, _)| e == evdev)
        .map(|&(_, code, extended)| WinScancode { code, extended })
}

#[allow(dead_code)]
pub fn win_to_evdev(scancode: u16, extended: bool) -> Option<u32> {
    // Windows occasionally emits 0x36 with extended=true for Right Shift.
    if scancode == 0x36 {
        return Some(KEY_RIGHTSHIFT);
    }
    KEY_MAP
        .iter()
        .find(|&&(_, c, ext)| c == scancode && ext == extended)
        .map(|&(e, _, _)| e)
}

/// Fallback mapping from Windows virtual key (`KBDLLHOOKSTRUCT::vkCode`) to Linux evdev
/// for modifier keys when hardware scancode/extended flags vary on laptop keyboards.
#[allow(dead_code)]
pub fn win_vk_to_modifier_evdev(vk: u32) -> Option<u32> {
    match vk {
        0x5B => Some(KEY_LEFTMETA),   // VK_LWIN
        0x5C => Some(KEY_RIGHTMETA),  // VK_RWIN
        0xA0 => Some(KEY_LEFTSHIFT),  // VK_LSHIFT
        0xA1 => Some(KEY_RIGHTSHIFT), // VK_RSHIFT
        0xA2 => Some(KEY_LEFTCTRL),   // VK_LCONTROL
        0xA3 => Some(KEY_RIGHTCTRL),  // VK_RCONTROL
        0xA4 => Some(KEY_LEFTALT),    // VK_LMENU
        0xA5 => Some(KEY_RIGHTALT),   // VK_RMENU
        _ => None,
    }
}

/// Returns true if `evdev` is one of the 8 standard modifier keys (Shift/Ctrl/Alt/Meta).
pub fn is_modifier_evdev(evdev: u32) -> bool {
    matches!(
        evdev,
        KEY_LEFTSHIFT
            | KEY_RIGHTSHIFT
            | KEY_LEFTCTRL
            | KEY_RIGHTCTRL
            | KEY_LEFTALT
            | KEY_RIGHTALT
            | KEY_LEFTMETA
            | KEY_RIGHTMETA
    )
}

/// Check if the currently pressed evdev key set matches any emergency release chord:
/// - Left Ctrl + Right Ctrl
/// - Ctrl + Alt + Backspace
/// - Ctrl + Shift + F12
pub fn is_emergency_release(pressed: &std::collections::HashSet<u32>) -> bool {
    let lctrl = pressed.contains(&KEY_LEFTCTRL);
    let rctrl = pressed.contains(&KEY_RIGHTCTRL);
    let any_ctrl = lctrl || rctrl;
    let any_alt = pressed.contains(&KEY_LEFTALT) || pressed.contains(&KEY_RIGHTALT);
    let any_shift = pressed.contains(&KEY_LEFTSHIFT) || pressed.contains(&KEY_RIGHTSHIFT);

    (lctrl && rctrl)
        || (any_ctrl && any_alt && pressed.contains(&KEY_BACKSPACE))
        || (any_ctrl && any_shift && pressed.contains(&KEY_F12))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn roundtrip_all_mapped_keys() {
        for &(evdev, code, ext) in KEY_MAP {
            let win = evdev_to_win(evdev).expect("evdev -> win should succeed");
            assert_eq!(win, WinScancode { code, extended: ext });
            let back = win_to_evdev(win.code, win.extended).expect("win -> evdev should succeed");
            assert_eq!(back, evdev, "mismatch for evdev {evdev} / win {code:#x} ext={ext}");
        }
    }

    #[test]
    fn emergency_release_chords() {
        let mut s = HashSet::new();
        s.insert(KEY_LEFTCTRL);
        assert!(!is_emergency_release(&s));

        s.insert(KEY_RIGHTCTRL);
        assert!(is_emergency_release(&s));

        s.clear();
        s.insert(KEY_LEFTCTRL);
        s.insert(KEY_LEFTALT);
        s.insert(KEY_BACKSPACE);
        assert!(is_emergency_release(&s));

        s.clear();
        s.insert(KEY_LEFTCTRL);
        s.insert(KEY_LEFTSHIFT);
        s.insert(KEY_F12);
        assert!(is_emergency_release(&s));
    }

    #[test]
    fn modifier_helpers_cover_all_eight_modifiers() {
        let mods = [
            (0x5B, KEY_LEFTMETA),
            (0x5C, KEY_RIGHTMETA),
            (0xA0, KEY_LEFTSHIFT),
            (0xA1, KEY_RIGHTSHIFT),
            (0xA2, KEY_LEFTCTRL),
            (0xA3, KEY_RIGHTCTRL),
            (0xA4, KEY_LEFTALT),
            (0xA5, KEY_RIGHTALT),
        ];
        for (vk, evdev) in mods {
            assert_eq!(win_vk_to_modifier_evdev(vk), Some(evdev));
            assert!(is_modifier_evdev(evdev));
        }
        assert_eq!(win_vk_to_modifier_evdev(0x41), None);
        assert!(!is_modifier_evdev(30)); // KEY_A
    }
}
