use std::thread;

use anyhow::{Context, Result};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    SaveClip,
    ToggleRecording,
    Quit,
}

pub struct Tray {
    _icon: TrayIcon,
}

struct MenuIds {
    show: MenuId,
    save: MenuId,
    record: MenuId,
    quit: MenuId,
}

impl Tray {
    pub fn new() -> Result<Self> {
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

        spawn_forwarders(ids)?;

        Ok(Self { _icon: icon })
    }
}

fn dispatch(command: TrayCommand) -> bool {
    slint::invoke_from_event_loop(move || super::with_state(|state| state.on_tray(command))).is_ok()
}

fn spawn_forwarders(ids: MenuIds) -> Result<()> {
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
                if !dispatch(command) {
                    break;
                }
            }
        })?;

    thread::Builder::new()
        .name("unravel-tray-icon".into())
        .spawn(move || {
            while let Ok(event) = TrayIconEvent::receiver().recv() {
                if let TrayIconEvent::DoubleClick { .. } = event {
                    if !dispatch(TrayCommand::Show) {
                        break;
                    }
                }
            }
        })?;

    Ok(())
}

fn build_icon() -> Result<Icon> {
    const SIZE: u32 = 32;
    Icon::from_rgba(include_bytes!("../../../assets/tray.rgba").to_vec(), SIZE, SIZE)
        .context("could not build the tray icon image")
}
