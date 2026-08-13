//! The notification-area icon.
//!
//! Closing the window hides it rather than quitting, because the whole point of
//! a replay buffer is that it is running when something worth keeping happens.
//! Quitting is deliberate, from the tray menu.
//!
//! Tray events are forwarded off a dedicated thread rather than polled from the
//! interface. A hidden window is not redrawn, so polling would mean the menu
//! did nothing at exactly the times it matters most — the forwarding thread
//! wakes the event loop instead.

use std::thread;

use anyhow::{Context, Result};
use crossbeam_channel::{unbounded, Receiver, Sender};
use eframe::egui;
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
    events: Receiver<TrayCommand>,
}

impl Tray {
    pub fn new(ctx: egui::Context) -> Result<Self> {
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

        let ids = MenuIds {
            show: show.id().clone(),
            save: save.id().clone(),
            record: record.id().clone(),
            quit: quit.id().clone(),
        };

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("rewind — replay buffer")
            .with_icon(build_icon()?)
            .build()
            .context("could not create the tray icon")?;

        let (sender, events) = unbounded();
        spawn_forwarder(ctx, ids, sender)?;

        Ok(Self {
            _icon: icon,
            events,
        })
    }

    /// Commands received since the last call.
    pub fn poll(&self) -> Vec<TrayCommand> {
        self.events.try_iter().collect()
    }
}

struct MenuIds {
    show: tray_icon::menu::MenuId,
    save: tray_icon::menu::MenuId,
    record: tray_icon::menu::MenuId,
    quit: tray_icon::menu::MenuId,
}

/// Blocks on the tray's global channels and forwards what arrives, waking the
/// interface each time so a hidden window still reacts.
fn spawn_forwarder(ctx: egui::Context, ids: MenuIds, sender: Sender<TrayCommand>) -> Result<()> {
    let menu_ctx = ctx.clone();
    let menu_sender = sender.clone();
    thread::Builder::new()
        .name("rewind-tray-menu".into())
        .spawn(move || {
            while let Ok(event) = MenuEvent::receiver().recv() {
                let id = event.id();
                let command = if *id == ids.show {
                    TrayCommand::Show
                } else if *id == ids.save {
                    TrayCommand::SaveClip
                } else if *id == ids.record {
                    TrayCommand::ToggleRecording
                } else if *id == ids.quit {
                    TrayCommand::Quit
                } else {
                    continue;
                };

                if menu_sender.send(command).is_err() {
                    break;
                }
                menu_ctx.request_repaint();
            }
        })?;

    thread::Builder::new()
        .name("rewind-tray-icon".into())
        .spawn(move || {
            while let Ok(event) = TrayIconEvent::receiver().recv() {
                // Double-clicking the icon is the conventional way to bring an
                // application back from the notification area.
                if let TrayIconEvent::DoubleClick { .. } = event {
                    if sender.send(TrayCommand::Show).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            }
        })?;

    Ok(())
}

/// Draws the icon rather than shipping an image file, so the executable stays a
/// single self-contained binary.
///
/// A rewind arrow: a filled circle with two left-pointing triangles cut out.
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
