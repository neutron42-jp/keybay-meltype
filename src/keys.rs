use crate::types::RawKeyEvent;

/// X11 keysym -> Windows Virtual Key code matching `Meltype/linux/fcitx5/meltype.cpp`.
pub fn special_vk(keysym: u32) -> Option<i32> {
    let vk = match keysym {
        0xff0d | 0xff8d => 0x0D, // Return, KP_Enter
        0xff09 | 0xff89 => 0x09, // Tab, KP_Tab
        0x0020 => 0x20,          // Space
        0xff08 => 0x08,          // BackSpace
        0xffff | 0xff9f => 0x2E, // Delete, KP_Delete
        0xff1b => 0x1B,          // Escape
        0xff51 | 0xff96 => 0x25, // Left, KP_Left
        0xff52 | 0xff97 => 0x26, // Up, KP_Up
        0xff53 | 0xff98 => 0x27, // Right, KP_Right
        0xff54 | 0xff99 => 0x28, // Down, KP_Down
        0xff50 | 0xff95 => 0x24, // Home, KP_Home
        0xff57 | 0xff9c => 0x23, // End, KP_End
        0xff55 | 0xff9a => 0x21, // Page_Up, KP_Prior
        0xff56 | 0xff9b => 0x22, // Page_Down, KP_Next
        0xffbe => 0x70,          // F1
        0xffbf => 0x71,          // F2
        0xffc0 => 0x72,          // F3
        0xffc1 => 0x73,          // F4
        0xffc2 => 0x74,          // F5
        0xffc3 => 0x75,          // F6
        0xffc4 => 0x76,          // F7
        0xffc5 => 0x77,          // F8
        0xffc6 => 0x78,          // F9
        0xffc7 => 0x79,          // F10
        0xffc8 => 0x7A,          // F11
        0xffc9 => 0x7B,          // F12
        // Japanese IME mode keys
        0xff2a | 0xff29 | 0xff28 => 0x19, // Zenkaku_Hankaku / Hankaku / Zenkaku
        0xff30 => 0xF0,                   // Eisu_toggle
        0xff27 | 0xff25 => 0x15,          // Hiragana_Katakana / Hiragana
        0xff26 => 0x15,                   // Katakana
        0xff23 => 0x1C,                   // Henkan
        0xff22 => 0x1D,                   // Muhenkan
        0xffe5 => 0x14,                   // Caps_Lock
        _ => return None,
    };
    Some(vk)
}

pub fn keypad_vk(keysym: u32) -> Option<i32> {
    if (0xffb0..=0xffb9).contains(&keysym) {
        return Some(0x60 + (keysym - 0xffb0) as i32);
    }
    let vk = match keysym {
        0xffaa => 0x6A, // KP_Multiply
        0xffab => 0x6B, // KP_Add
        0xffac => 0x6C, // KP_Separator
        0xffad => 0x6D, // KP_Subtract
        0xffae => 0x6E, // KP_Decimal
        0xffaf => 0x6F, // KP_Divide
        _ => return None,
    };
    Some(vk)
}

pub fn alt_vk(keysym: u32) -> Option<i32> {
    match keysym {
        0xffe9 => Some(0xA4), // Alt_L -> VK_LMENU
        0xffea => Some(0xA5), // Alt_R -> VK_RMENU
        _ => None,
    }
}

pub fn is_shift_keysym(keysym: u32) -> bool {
    keysym == 0xffe1 || keysym == 0xffe2
}

pub fn printable_codepoint(key: &RawKeyEvent) -> u32 {
    if let Some(ch) = key.utf8.chars().next()
        && key.utf8.chars().count() == 1
    {
        let code = ch as u32;
        if code >= 0x20 {
            return code;
        }
    }
    if (0x20..=0x7e).contains(&key.keysym) {
        return key.keysym;
    }
    0
}

pub fn resolve_vk_and_char(key: &RawKeyEvent) -> Option<(i32, u32)> {
    if let Some(vk) = special_vk(key.keysym) {
        let ch = if key.keysym == 0x0020 { 0x20 } else { 0 };
        return Some((vk, ch));
    }
    if let Some(vk) = keypad_vk(key.keysym) {
        let ch = printable_codepoint(key);
        return Some((vk, if ch >= 0x20 { ch } else { 0 }));
    }
    let ch = printable_codepoint(key);
    if ch == 0 {
        None
    } else {
        Some((0, ch))
    }
}
