//! Recording a hotkey by pressing it.
//!
//! Checkboxes for each modifier plus a text field made the user spell out a key
//! combination they were about to press anyway. This listens instead.

use eframe::egui;
use unravel_core::config::HotkeyBinding;

use super::theme;

/// Which binding is currently listening, if any. Only one at a time, so a
/// single field on the application is enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capture {
    pub active: Option<usize>,
}

/// Draws one binding row. `slot` identifies this row for capture purposes.
///
/// Returns true if the binding changed.
pub fn row(
    ui: &mut egui::Ui,
    slot: usize,
    label: &str,
    binding: &mut HotkeyBinding,
    capture: &mut Capture,
) -> bool {
    let mut changed = false;
    let listening = capture.active == Some(slot);

    ui.horizontal(|ui| {
        ui.add_sized([190.0, 22.0], egui::Label::new(label));

        let text = if listening {
            "Press a key...".to_string()
        } else {
            describe(binding)
        };

        let button = egui::Button::new(text).min_size(egui::vec2(190.0, 26.0));
        let response = if listening {
            ui.add(button.fill(theme::PRIMARY))
        } else {
            ui.add(button)
        };

        if response.clicked() {
            capture.active = if listening { None } else { Some(slot) };
        }

        if listening {
            if let Some(pressed) = read_pressed(ui.ctx()) {
                *binding = pressed;
                capture.active = None;
                changed = true;
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                capture.active = None;
            }
            // Keep repainting while listening so the key is picked up the
            // moment it arrives.
            ui.ctx().request_repaint();
        }

        if unravel_core::hotkey::key_from_name(&binding.key).is_none() {
            ui.colored_label(theme::INDIGO_300, "unusable");
        }
    });

    changed
}

/// Reads a complete combination, if one was pressed this frame.
///
/// Modifier-only presses are ignored: someone reaching for Ctrl+Shift+F9
/// presses Ctrl first, and taking that as the answer would make the control
/// impossible to use.
fn read_pressed(ctx: &egui::Context) -> Option<HotkeyBinding> {
    ctx.input(|input| {
        for event in &input.events {
            let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            if *key == egui::Key::Escape {
                continue;
            }
            let name = key_name(*key)?;

            return Some(HotkeyBinding {
                ctrl: modifiers.ctrl,
                alt: modifiers.alt,
                shift: modifiers.shift,
                // egui reports the Windows key as `command` on this platform.
                win: modifiers.command && !modifiers.ctrl,
                key: name,
            });
        }
        None
    })
}

/// Maps an egui key to the name the configuration and the hotkey registration
/// both use. Keys that cannot be registered return `None`.
fn key_name(key: egui::Key) -> Option<String> {
    use egui::Key;

    let name = match key {
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::F13 => "F13",
        Key::F14 => "F14",
        Key::F15 => "F15",
        Key::F16 => "F16",
        Key::F17 => "F17",
        Key::F18 => "F18",
        Key::F19 => "F19",
        Key::F20 => "F20",
        Key::A => "A",
        Key::B => "B",
        Key::C => "C",
        Key::D => "D",
        Key::E => "E",
        Key::F => "F",
        Key::G => "G",
        Key::H => "H",
        Key::I => "I",
        Key::J => "J",
        Key::K => "K",
        Key::L => "L",
        Key::M => "M",
        Key::N => "N",
        Key::O => "O",
        Key::P => "P",
        Key::Q => "Q",
        Key::R => "R",
        Key::S => "S",
        Key::T => "T",
        Key::U => "U",
        Key::V => "V",
        Key::W => "W",
        Key::X => "X",
        Key::Y => "Y",
        Key::Z => "Z",
        Key::Num0 => "0",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        Key::Num9 => "9",
        Key::Space => "Space",
        Key::Insert => "Insert",
        Key::Delete => "Delete",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        _ => return None,
    };

    Some(name.to_string())
}

/// A combination as a person would write it.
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
    fn known_keys_map_to_registrable_names() {
        for key in [
            egui::Key::F9,
            egui::Key::A,
            egui::Key::Num5,
            egui::Key::Insert,
        ] {
            let name = key_name(key).expect("should have a name");
            assert!(
                unravel_core::hotkey::key_from_name(&name).is_some(),
                "{name} is not registrable"
            );
        }
    }

    #[test]
    fn unsupported_keys_are_rejected() {
        assert_eq!(key_name(egui::Key::Escape), None);
        assert_eq!(key_name(egui::Key::Tab), None);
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
