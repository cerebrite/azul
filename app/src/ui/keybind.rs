use slint::platform::Key;
use unravel_core::config::HotkeyBinding;

const NAMED: [(Key, &str); 6] = [
    (Key::Insert, "Insert"),
    (Key::Delete, "Delete"),
    (Key::Home, "Home"),
    (Key::End, "End"),
    (Key::PageUp, "PageUp"),
    (Key::PageDown, "PageDown"),
];

pub fn key_name(text: &str) -> Option<String> {
    if matches!(text, "Mouse3" | "Mouse4" | "Mouse5") {
        return Some(text.to_string());
    }
    let mut chars = text.chars();
    let c = chars.next().filter(|_| chars.clone().next().is_none())?;
    if let Some((_, name)) = NAMED.iter().find(|(key, _)| char::from(*key) == c) {
        return Some(name.to_string());
    }
    match c {
        ' ' => Some("Space".into()),
        'a'..='z' | 'A'..='Z' | '0'..='9' => Some(c.to_ascii_uppercase().to_string()),
        '\u{F704}'..='\u{F71B}' => Some(format!("F{}", c as u32 - 0xF703)),
        _ => None,
    }
}

pub fn describe(binding: &HotkeyBinding) -> String {
    let mut parts = Vec::new();
    if binding.ctrl {
        parts.push("Ctrl");
    }
    if binding.alt {
        parts.push("Alt");
    }
    if binding.shift {
        parts.push("Shift");
    }
    if binding.win {
        parts.push("Win");
    }
    parts.push(&binding.key);
    parts.join(" + ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slint_keys_map_to_registrable_names() {
        for (text, name) in [
            ("\u{F70C}", "F9"),
            ("a", "A"),
            ("5", "5"),
            (" ", "Space"),
            ("\u{F727}", "Insert"),
            ("\u{7f}", "Delete"),
        ] {
            assert_eq!(key_name(text).as_deref(), Some(name));
            assert!(unravel_core::hotkey::key_from_name(name).is_some());
        }
    }

    #[test]
    fn keys_that_cannot_be_bound_are_rejected() {
        assert_eq!(key_name("\u{1b}"), None);
        assert_eq!(key_name("\t"), None);
        assert_eq!(key_name("\u{11}"), None);
        assert_eq!(key_name("ab"), None);
    }

    #[test]
    fn combinations_read_the_way_they_are_written() {
        let binding = HotkeyBinding {
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            key: "F9".into(),
        };
        assert_eq!(describe(&binding), "Ctrl + Shift + F9");
    }
}
