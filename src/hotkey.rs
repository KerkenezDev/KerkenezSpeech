use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};

use crate::win_util::last_win32_error_code;

pub const HOTKEY_PRESETS: &[&str] = &[
    "Ctrl+Alt+V",
    "Ctrl+Shift+Space",
    "Alt+Shift+V",
    "Win+Alt+V",
    "F9",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: u32,
    pub vk: u32,
    pub display: String,
}

#[derive(Debug, Clone)]
pub struct HotkeyRegistration {
    pub requested: String,
    pub active: Option<String>,
    pub fell_back: bool,
    pub error: Option<String>,
}

pub fn parse_hotkey(spec: &str) -> Result<HotkeySpec, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("Hotkey string is empty".to_string());
    }

    let mut modifiers: u32 = 0;
    let mut vk: Option<u32> = None;
    let mut mod_parts: Vec<&'static str> = Vec::new();
    let mut key_name = String::new();

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            return Err(format!("Invalid empty token in hotkey '{spec}'"));
        }

        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => {
                if (modifiers & MOD_CONTROL.0) == 0 {
                    modifiers |= MOD_CONTROL.0;
                    mod_parts.push("Ctrl");
                }
            }
            "alt" | "menu" => {
                if (modifiers & MOD_ALT.0) == 0 {
                    modifiers |= MOD_ALT.0;
                    mod_parts.push("Alt");
                }
            }
            "shift" => {
                if (modifiers & MOD_SHIFT.0) == 0 {
                    modifiers |= MOD_SHIFT.0;
                    mod_parts.push("Shift");
                }
            }
            "win" | "windows" | "super" | "meta" => {
                if (modifiers & MOD_WIN.0) == 0 {
                    modifiers |= MOD_WIN.0;
                    mod_parts.push("Win");
                }
            }
            _ => {
                if vk.is_some() {
                    return Err(format!("Multiple non-modifier keys in hotkey '{spec}'"));
                }
                let parsed_vk = parse_key_vk(part)?;
                vk = Some(parsed_vk.0);
                key_name = parsed_vk.1;
            }
        }
    }

    let key_vk = vk.ok_or_else(|| format!("No primary key found in hotkey '{spec}'"))?;

    // Require a modifier unless it is a function key or special key (e.g., F9, Pause)
    let is_standalone_safe = (0x70..=0x87).contains(&key_vk)
        || matches!(key_vk, 0x13 | 0x2C | 0x91); // Pause, PrintScreen, ScrollLock
    if modifiers == 0 && !is_standalone_safe {
        return Err(format!(
            "Hotkey '{spec}' requires at least one modifier (Ctrl, Alt, Shift, or Win)"
        ));
    }

    let mut display_parts: Vec<String> = mod_parts.into_iter().map(String::from).collect();
    display_parts.push(key_name);

    Ok(HotkeySpec {
        modifiers: modifiers | MOD_NOREPEAT.0,
        vk: key_vk,
        display: display_parts.join("+"),
    })
}

fn parse_key_vk(token: &str) -> Result<(u32, String), String> {
    let upper = token.trim().to_ascii_uppercase();

    if upper.len() == 1 {
        let ch = upper.chars().next().unwrap();
        if ch.is_ascii_alphabetic() || ch.is_ascii_digit() {
            return Ok((ch as u32, ch.to_string()));
        }
    }

    if let Some(rest) = upper.strip_prefix('F')
        && let Ok(n) = rest.parse::<u32>()
        && (1..=24).contains(&n)
    {
        return Ok((0x70 + (n - 1), format!("F{n}")));
    }

    match upper.as_str() {
        "SPACE" | "SPACEBAR" => Ok((0x20, "Space".to_string())),
        "TAB" => Ok((0x09, "Tab".to_string())),
        "ENTER" | "RETURN" => Ok((0x0D, "Enter".to_string())),
        "ESC" | "ESCAPE" => Ok((0x1B, "Esc".to_string())),
        "BACKSPACE" | "BACK" => Ok((0x08, "Backspace".to_string())),
        "INSERT" | "INS" => Ok((0x2D, "Insert".to_string())),
        "DELETE" | "DEL" => Ok((0x2E, "Delete".to_string())),
        "HOME" => Ok((0x24, "Home".to_string())),
        "END" => Ok((0x23, "End".to_string())),
        "PAGEUP" | "PGUP" => Ok((0x21, "PageUp".to_string())),
        "PAGEDOWN" | "PGDN" => Ok((0x22, "PageDown".to_string())),
        "UP" => Ok((0x26, "Up".to_string())),
        "DOWN" => Ok((0x28, "Down".to_string())),
        "LEFT" => Ok((0x25, "Left".to_string())),
        "RIGHT" => Ok((0x27, "Right".to_string())),
        "PAUSE" | "BREAK" => Ok((0x13, "Pause".to_string())),
        "CAPSLOCK" | "CAPS" => Ok((0x14, "CapsLock".to_string())),
        "SCROLLLOCK" => Ok((0x91, "ScrollLock".to_string())),
        "NUMLOCK" => Ok((0x90, "NumLock".to_string())),
        "PRINTSCREEN" | "PRTSC" => Ok((0x2C, "PrintScreen".to_string())),
        ";" | "SEMICOLON" | "OEM_1" => Ok((0xBA, ";".to_string())),
        "=" | "PLUS" | "OEM_PLUS" => Ok((0xBB, "=".to_string())),
        "," | "COMMA" | "OEM_COMMA" => Ok((0xBC, ",".to_string())),
        "-" | "MINUS" | "OEM_MINUS" => Ok((0xBD, "-".to_string())),
        "." | "PERIOD" | "OEM_PERIOD" => Ok((0xBE, ".".to_string())),
        "/" | "SLASH" | "OEM_2" => Ok((0xBF, "/".to_string())),
        "`" | "GRAVE" | "TILDE" | "OEM_3" => Ok((0xC0, "`".to_string())),
        "[" | "LBRACKET" | "OEM_4" => Ok((0xDB, "[".to_string())),
        "\\" | "BACKSLASH" | "OEM_5" => Ok((0xDC, "\\".to_string())),
        "]" | "RBRACKET" | "OEM_6" => Ok((0xDD, "]".to_string())),
        "'" | "QUOTE" | "OEM_7" => Ok((0xDE, "'".to_string())),
        _ => Err(format!("Unsupported hotkey key '{token}'")),
    }
}

pub fn register_with_fallback(hwnd: HWND, id: i32, configured: &str) -> HotkeyRegistration {
    unsafe {
        let _ = UnregisterHotKey(hwnd, id);
    }

    let first_error: Option<String>;

    match parse_hotkey(configured) {
        Ok(spec) => {
            if try_register(hwnd, id, &spec) {
                return HotkeyRegistration {
                    requested: configured.to_string(),
                    active: Some(spec.display),
                    fell_back: false,
                    error: None,
                };
            }
            let err_code = last_win32_error_code();
            first_error = Some(format!(
                "RegisterHotKey('{}') failed (Win32 error {}) — likely claimed by Windows/another app",
                spec.display, err_code
            ));
        }
        Err(e) => {
            first_error = Some(e);
        }
    }

    for &preset in HOTKEY_PRESETS {
        if preset.eq_ignore_ascii_case(configured.trim()) {
            continue;
        }
        if let Ok(spec) = parse_hotkey(preset)
            && try_register(hwnd, id, &spec)
        {
            return HotkeyRegistration {
                requested: configured.to_string(),
                active: Some(spec.display),
                fell_back: true,
                error: first_error,
            };
        }
    }

    HotkeyRegistration {
        requested: configured.to_string(),
        active: None,
        fell_back: false,
        error: first_error.or_else(|| Some("All fallback hotkeys failed to register".to_string())),
    }
}

fn try_register(hwnd: HWND, id: i32, spec: &HotkeySpec) -> bool {
    unsafe {
        RegisterHotKey(
            hwnd,
            id,
            windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(spec.modifiers),
            spec.vk,
        )
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chords_and_normalizes_display() {
        let s = parse_hotkey("ctrl + alt + v").unwrap();
        assert_eq!(s.display, "Ctrl+Alt+V");
        assert_eq!(s.vk, b'V' as u32);
        assert_eq!(s.modifiers, MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0);

        let w = parse_hotkey("Win+Shift+Space").unwrap();
        assert_eq!(w.display, "Win+Shift+Space");
        assert_eq!(w.vk, 0x20);

        let f = parse_hotkey("f9").unwrap();
        assert_eq!(f.display, "F9");
        assert_eq!(f.vk, 0x78);
    }

    #[test]
    fn rejects_invalid_hotkeys() {
        assert!(parse_hotkey("").is_err());
        assert!(parse_hotkey("V").is_err());
        assert!(parse_hotkey("Ctrl+Alt").is_err());
        assert!(parse_hotkey("Ctrl+A+B").is_err());
        assert!(parse_hotkey("Ctrl+UnknownKey").is_err());
    }
}
