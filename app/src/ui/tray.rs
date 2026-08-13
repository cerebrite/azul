//! The notification-area icon.
//!
//! Closing the window hides it rather than quitting, because the whole point of
//! a replay buffer is that it is running when something worth keeping happens.
//! Quitting is deliberate, from the tray menu.

use anyhow::{Context, Result};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// What the user picked in the notification area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    SaveClip,
    ToggleRecording,
    Quit,
}

pub struct Tray {
    // Dropping the icon removes it from the notification area, so it is kept
    // alive for the life of the application even though nothing reads it.
    _icon: TrayIcon,
    show_id: tray_icon::menu::MenuId,
    save_id: tray_icon::menu::MenuId,
    record_id: tray_icon::menu::MenuId,
    quit_id: tray_icon::menu::MenuId,
}

impl Tray {
    pub fn new() -> Result<Self> {
        let menu = Menu::new();

        let show = MenuItem::new("Open rewind", true, None);
        let save = MenuItem::new("Save clip", true, None);
        let record = MenuItem::new("Start/stop recording", true, None);
        let quit = MenuItem::new("Quit", true, None);

        menu.append(&show).context("could not build the tray menu")?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&save)?;
        menu.append(&record)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&quit)?;

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("rewind — replay buffer")
            .with_icon(build_icon()?)
            .build()
            .context("could not create the tray icon")?;

        Ok(Self {
            _icon: icon,
            show_id: show.id().clone(),
            save_id: save.id().clone(),
            record_id: record.id().clone(),
            quit_id: quit.id().clone(),
        })
    }

    /// Collects whatever happened in the notification area since the last call.
    ///
    /// Both channels are drained every frame; they are unbounded, and leaving
    /// events in them would make the tray feel unresponsive.
    pub fn poll(&self) -> Vec<TrayCommand> {
        let mut commands = Vec::new();

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            let id = event.id();
            if *id == self.show_id {
                commands.push(TrayCommand::Show);
            } else if *id == self.save_id {
                commands.push(TrayCommand::SaveClip);
            } else if *id == self.record_id {
                commands.push(TrayCommand::ToggleRecording);
            } else if *id == self.quit_id {
                commands.push(TrayCommand::Quit);
            }
        }

        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            // Double-clicking the icon is the conventional way to bring an
            // application back from the notification area.
            if let TrayIconEvent::DoubleClick { .. } = event {
                commands.push(TrayCommand::Show);
            }
        }

        commands
    }
}

/// Draws the icon rather than shipping an image file, so the executable stays a
/// single self-contained binary.
///
/// A rewind arrow: a filled circle with a left-pointing triangle cut out of it.
fn build_icon() -> Result<Icon> {
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    let centre = (SIZE as f32 - 1.0) / 2.0;
    let radius = centre - 1.0;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - centre;
            let dy = y as f32 - centre;
            let distance = (dx * dx + dy * dy).sqrt();
            if distance > radius {
                continue;
            }

            // Two triangles pointing left, as on a rewind button.
            let in_triangle = |offset: f32| {
                let tx = dx - offset;
                // Widens towards the right, so the point is on the left.
                tx > -7.0 && tx < 1.0 && dy.abs() <= (tx + 7.0) * 0.62
            };
            let marked = in_triangle(3.5) || in_triangle(-3.5);

            let index = ((y * SIZE + x) * 4) as usize;
            let (r, g, b) = if marked {
                (0xF2, 0xF5, 0xF8)
            } else {
                (0x2E, 0x6C, 0xB8)
            };
            // Feather the outer pixel so the circle does not look ragged.
            let alpha = ((radius - distance).clamp(0.0, 1.0) * 255.0) as u8;

            rgba[index] = r;
            rgba[index + 1] = g;
            rgba[index + 2] = b;
            rgba[index + 3] = alpha;
        }
    }

    Icon::from_rgba(rgba, SIZE, SIZE).context("could not build the tray icon image")
}
