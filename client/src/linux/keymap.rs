//! Bidirectional mapping between Linux evdev keycodes (and X11 keycodes = evdev + 8)
//! and PC Set-1 scancodes used on the uulan wire protocol (PROTOCOL.md).

/// Converts a Linux evdev keycode (`KEY_*` from linux/input-event-codes.h) to a PC Set-1 scancode
/// (extended keys use high byte 0xE0, Pause uses 0xE11D).
pub fn evdev_to_scancode(evdev: u16) -> Option<u16> {
    let sc = match evdev {
        // Row 1: Esc, 1..=, Backspace
        1 => 0x0001,  // KEY_ESC
        2 => 0x0002,  // KEY_1
        3 => 0x0003,  // KEY_2
        4 => 0x0004,  // KEY_3
        5 => 0x0005,  // KEY_4
        6 => 0x0006,  // KEY_5
        7 => 0x0007,  // KEY_6
        8 => 0x0008,  // KEY_7
        9 => 0x0009,  // KEY_8
        10 => 0x000A, // KEY_9
        11 => 0x000B, // KEY_0
        12 => 0x000C, // KEY_MINUS
        13 => 0x000D, // KEY_EQUAL
        14 => 0x000E, // KEY_BACKSPACE
        // Row 2: Tab, Q..], Enter
        15 => 0x000F, // KEY_TAB
        16 => 0x0010, // KEY_Q
        17 => 0x0011, // KEY_W
        18 => 0x0012, // KEY_E
        19 => 0x0013, // KEY_R
        20 => 0x0014, // KEY_T
        21 => 0x0015, // KEY_Y
        22 => 0x0016, // KEY_U
        23 => 0x0017, // KEY_I
        24 => 0x0018, // KEY_O
        25 => 0x0019, // KEY_P
        26 => 0x001A, // KEY_LEFTBRACE
        27 => 0x001B, // KEY_RIGHTBRACE
        28 => 0x001C, // KEY_ENTER
        // Modifiers + Row 3: LCtrl, A..', Grave, LShift, Backslash
        29 => 0x001D, // KEY_LEFTCTRL
        30 => 0x001E, // KEY_A
        31 => 0x001F, // KEY_S
        32 => 0x0020, // KEY_D
        33 => 0x0021, // KEY_F
        34 => 0x0022, // KEY_G
        35 => 0x0023, // KEY_H
        36 => 0x0024, // KEY_J
        37 => 0x0025, // KEY_K
        38 => 0x0026, // KEY_L
        39 => 0x0027, // KEY_SEMICOLON
        40 => 0x0028, // KEY_APOSTROPHE
        41 => 0x0029, // KEY_GRAVE
        42 => 0x002A, // KEY_LEFTSHIFT
        43 => 0x002B, // KEY_BACKSLASH
        // Row 4: Z../, RShift, KP*, LAlt, Space, CapsLock
        44 => 0x002C, // KEY_Z
        45 => 0x002D, // KEY_X
        46 => 0x002E, // KEY_C
        47 => 0x002F, // KEY_V
        48 => 0x0030, // KEY_B
        49 => 0x0031, // KEY_N
        50 => 0x0032, // KEY_M
        51 => 0x0033, // KEY_COMMA
        52 => 0x0034, // KEY_DOT
        53 => 0x0035, // KEY_SLASH
        54 => 0x0036, // KEY_RIGHTSHIFT
        55 => 0x0037, // KEY_KPASTERISK
        56 => 0x0038, // KEY_LEFTALT
        57 => 0x0039, // KEY_SPACE
        58 => 0x003A, // KEY_CAPSLOCK
        // F1..F10
        59 => 0x003B, // KEY_F1
        60 => 0x003C, // KEY_F2
        61 => 0x003D, // KEY_F3
        62 => 0x003E, // KEY_F4
        63 => 0x003F, // KEY_F5
        64 => 0x0040, // KEY_F6
        65 => 0x0041, // KEY_F7
        66 => 0x0042, // KEY_F8
        67 => 0x0043, // KEY_F9
        68 => 0x0044, // KEY_F10
        // Locks + Numpad
        69 => 0x0045, // KEY_NUMLOCK
        70 => 0x0046, // KEY_SCROLLLOCK
        71 => 0x0047, // KEY_KP7
        72 => 0x0048, // KEY_KP8
        73 => 0x0049, // KEY_KP9
        74 => 0x004A, // KEY_KPMINUS
        75 => 0x004B, // KEY_KP4
        76 => 0x004C, // KEY_KP5
        77 => 0x004D, // KEY_KP6
        78 => 0x004E, // KEY_KPPLUS
        79 => 0x004F, // KEY_KP1
        80 => 0x0050, // KEY_KP2
        81 => 0x0051, // KEY_KP3
        82 => 0x0052, // KEY_KP0
        83 => 0x0053, // KEY_KPDOT
        86 => 0x0056, // KEY_102ND
        87 => 0x0057, // KEY_F11
        88 => 0x0058, // KEY_F12
        // Extended keys
        96 => 0xE01C,  // KEY_KPENTER
        97 => 0xE01D,  // KEY_RIGHTCTRL
        98 => 0xE035,  // KEY_KPSLASH
        99 => 0xE037,  // KEY_SYSRQ (PrintScreen)
        100 => 0xE038, // KEY_RIGHTALT
        102 => 0xE047, // KEY_HOME
        103 => 0xE048, // KEY_UP
        104 => 0xE049, // KEY_PAGEUP
        105 => 0xE04B, // KEY_LEFT
        106 => 0xE04D, // KEY_RIGHT
        107 => 0xE04F, // KEY_END
        108 => 0xE050, // KEY_DOWN
        109 => 0xE051, // KEY_PAGEDOWN
        110 => 0xE052, // KEY_INSERT
        111 => 0xE053, // KEY_DELETE
        113 => 0xE020, // KEY_MUTE
        114 => 0xE02E, // KEY_VOLUMEDOWN
        115 => 0xE030, // KEY_VOLUMEUP
        117 => 0x0059, // KEY_KPEQUAL
        119 => 0xE11D, // KEY_PAUSE
        125 => 0xE05B, // KEY_LEFTMETA (Super/Win/Cmd)
        126 => 0xE05C, // KEY_RIGHTMETA
        127 => 0xE05D, // KEY_COMPOSE (Menu)
        183 => 0x0064, // KEY_F13
        184 => 0x0065, // KEY_F14
        185 => 0x0066, // KEY_F15
        186 => 0x0067, // KEY_F16
        187 => 0x0068, // KEY_F17
        188 => 0x0069, // KEY_F18
        189 => 0x006A, // KEY_F19
        190 => 0x006B, // KEY_F20
        _ => return None,
    };
    Some(sc)
}

/// Converts a PC Set-1 scancode to a Linux evdev keycode (`KEY_*`).
pub fn scancode_to_evdev(sc: u16) -> Option<u16> {
    let ev = match sc {
        0x0001..=0x0053 => sc,
        0x0056 => 86,
        0x0057 => 87,
        0x0058 => 88,
        0x0059 => 117,
        0x0064 => 183,
        0x0065 => 184,
        0x0066 => 185,
        0x0067 => 186,
        0x0068 => 187,
        0x0069 => 188,
        0x006A => 189,
        0x006B => 190,
        0xE01C => 96,
        0xE01D => 97,
        0xE020 => 113,
        0xE02E => 114,
        0xE030 => 115,
        0xE035 => 98,
        0xE037 => 99,
        0xE038 => 100,
        0xE047 => 102,
        0xE048 => 103,
        0xE049 => 104,
        0xE04B => 105,
        0xE04D => 106,
        0xE04F => 107,
        0xE050 => 108,
        0xE051 => 109,
        0xE052 => 110,
        0xE053 => 111,
        0xE05B => 125,
        0xE05C => 126,
        0xE05D => 127,
        0xE11D => 119,
        _ => return None,
    };
    Some(ev)
}

/// X11 evdev keycode = linux evdev code + 8.
pub fn x11_keycode_to_scancode(x11_keycode: u8) -> Option<u16> {
    (x11_keycode >= 8).then(|| (x11_keycode - 8) as u16).and_then(evdev_to_scancode)
}

/// PC Set-1 scancode -> X11 evdev keycode (evdev + 8).
pub fn scancode_to_x11_keycode(sc: u16) -> Option<u8> {
    scancode_to_evdev(sc).and_then(|e| u8::try_from(e + 8).ok())
}

/// Letter for Ctrl+Alt+Shift hotkey check, from a PC Set-1 scancode.
pub fn scancode_hotkey_letter(sc: u16) -> Option<char> {
    match sc {
        0x0021 => Some('F'),
        0x0022 => Some('G'),
        0x0018 => Some('O'),
        0x0014 => Some('T'),
        0x001F => Some('S'),
        0x0032 => Some('M'),
        0x0010 => Some('Q'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_common_keys() {
        let keys = [
            1, 2, 14, 15, 16, 28, 29, 30, 42, 56, 57, 58, 59, 68, 87, 88, 96, 97, 100, 102, 103, 105, 106, 108, 111, 119, 125, 126, 127,
        ];
        for ev in keys {
            let sc = evdev_to_scancode(ev).expect("evdev mapped");
            assert_eq!(scancode_to_evdev(sc), Some(ev), "round-trip failed for evdev={ev} sc={sc:#x}");
            let xk = scancode_to_x11_keycode(sc).expect("x11 keycode");
            assert_eq!(x11_keycode_to_scancode(xk), Some(sc));
        }
    }

    #[test]
    fn hotkeys_match_letters() {
        assert_eq!(scancode_hotkey_letter(evdev_to_scancode(33).unwrap()), Some('F'));
        assert_eq!(scancode_hotkey_letter(evdev_to_scancode(34).unwrap()), Some('G'));
        assert_eq!(scancode_hotkey_letter(evdev_to_scancode(24).unwrap()), Some('O'));
        assert_eq!(scancode_hotkey_letter(evdev_to_scancode(20).unwrap()), Some('T'));
        assert_eq!(scancode_hotkey_letter(evdev_to_scancode(31).unwrap()), Some('S'));
        assert_eq!(scancode_hotkey_letter(evdev_to_scancode(50).unwrap()), Some('M'));
        assert_eq!(scancode_hotkey_letter(evdev_to_scancode(16).unwrap()), Some('Q'));
    }
}
