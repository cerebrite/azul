//! The notification-area icon.
//!
//! Closing the window hides it rather than quitting, because the whole point of
//! a replay buffer is that it is running when something worth keeping happens.
//! Quitting is deliberate, from the tray menu.
//!
//! Tray events are forwarded off a dedicated thread rather than polled from the
//! interface. A hidden window is not redrawn, so polling would mean the menu
//! did nothing at exactly the times it matters most, the forwarding thread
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

        let show = MenuItem::new("Open unravel", true, None);
        let save = MenuItem::new("Save clip", true, None);
        let record = MenuItem::new("Start/stop recording", true, None);
        let quit = MenuItem::new("Quit", true, None);

        menu.append(&show)
            .context("could not build the tray menu")?;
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
            .with_tooltip("unravel replay buffer")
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
        .name("unravel-tray-menu".into())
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
        .name("unravel-tray-icon".into())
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
/// The same shape the installer and the executable carry, from the same code,
/// so they cannot drift apart. See [`crate::mark`].
fn build_icon() -> Result<Icon> {
    const SIZE: u32 = 32;
    Icon::from_rgba(crate::mark::draw(SIZE), SIZE, SIZE)
        .context("could not build the tray icon image")
}
