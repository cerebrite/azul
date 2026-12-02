use unravel_core::config::HotkeyBinding;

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
