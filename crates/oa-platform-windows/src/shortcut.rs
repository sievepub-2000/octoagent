//! Shortcut strings from the settings ("Ctrl+Shift+X") as modifier flags and a virtual-key
//! code. Pure, so it is tested on every platform; `hotkey.rs` registers the result.

/// A parsed shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// Windows virtual-key code of the key.
    pub vk: u32,
}

/// `"Ctrl+Shift+X"`, `"Alt+F2"`, `"Win+Space"` … (case-insensitive). `None` for an empty or
/// unknown string, or one without a modifier (a bare key would be taken from every program).
#[must_use]
pub fn parse(text: &str) -> Option<Shortcut> {
    let mut s = Shortcut {
        ctrl: false,
        alt: false,
        shift: false,
        win: false,
        vk: 0,
    };
    for part in text.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => s.ctrl = true,
            "alt" => s.alt = true,
            "shift" => s.shift = true,
            "win" | "meta" | "super" | "cmd" => s.win = true,
            key => {
                if s.vk != 0 {
                    return None;
                }
                s.vk = vk_of(key)?;
            }
        }
    }
    (s.vk != 0 && (s.ctrl || s.alt || s.win)).then_some(s)
}

fn vk_of(key: &str) -> Option<u32> {
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.clone().next()) {
        let c = c.to_ascii_uppercase();
        if c.is_ascii_alphanumeric() {
            return Some(c as u32);
        }
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(0x6F + n);
    }
    Some(match key {
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "esc" | "escape" => 0x1B,
        "backspace" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "`" => 0xC0,
        "-" => 0xBD,
        "=" => 0xBB,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        ";" => 0xBA,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_strings_parse() {
        let s = parse("Ctrl+Shift+X").unwrap();
        assert!(s.ctrl && s.shift && !s.alt && !s.win);
        assert_eq!(s.vk, 0x58);
        assert_eq!(parse("alt + f2").map(|s| s.vk), Some(0x71));
        assert_eq!(parse("Win+Space").map(|s| s.vk), Some(0x20));
        assert_eq!(parse("Ctrl+1").map(|s| s.vk), Some(0x31));
        assert!(parse("").is_none());
        assert!(parse("X").is_none(), "a bare key is refused");
        assert!(parse("Shift+X").is_none(), "Shift alone types capitals");
        assert!(parse("Ctrl+X+Y").is_none());
        assert!(parse("Ctrl+Banana").is_none());
    }
}
