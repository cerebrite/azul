use std::cell::Cell;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use discord_rich_presence::activity::{Activity, Assets, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
use azul_core::config::Game;

const CLIENT_ID: &str = "1580608893191725078";
const SITE: &str = "https://getazul.cc";

pub struct Presence {
    sender: Sender<Option<&'static Game>>,
    game: Cell<Option<&'static Game>>,
    enabled: Cell<bool>,
}

impl Presence {
    pub fn start(enabled: bool) -> Self {
        let (sender, receiver) = channel::<Option<&'static Game>>();
        std::thread::Builder::new()
            .name("azul-discord".into())
            .spawn(move || {
                let mut client = DiscordIpcClient::new(CLIENT_ID);
                let (mut connected, mut dirty) = (false, false);
                let (mut game, mut since) = (None::<&'static Game>, 0);
                let (mut last, mut gone) = (None, 0);
                loop {
                    match receiver.recv_timeout(Duration::from_secs(15)) {
                        Ok(next) => {
                            match next {
                                Some(g) => {
                                    if last != Some(g.process) || (game.is_none() && now() - gone > 60) {
                                        since = now();
                                    }
                                    last = Some(g.process);
                                }
                                None if game.is_some() => gone = now(),
                                None => {}
                            }
                            game = next;
                            dirty = true;
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                    if !connected && game.is_some() {
                        connected = client.connect().is_ok();
                        dirty |= connected;
                    }
                    if connected && dirty {
                        let sent = match game {
                            Some(game) => client.set_activity(activity(game, since)),
                            None => client.clear_activity(),
                        };
                        dirty = sent.is_err();
                        if dirty {
                            let _ = client.close();
                            connected = false;
                        }
                    }
                }
            })
            .unwrap();
        Self {
            sender,
            game: Cell::new(None),
            enabled: Cell::new(enabled),
        }
    }

    pub fn show(&self, game: Option<&'static Game>) {
        self.game.set(game);
        self.send();
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.set(enabled);
        self.send();
    }

    fn send(&self) {
        let _ = self.sender.send(self.game.get().filter(|_| self.enabled.get()));
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn art(game: &'static Game) -> String {
    match game.art {
        "roblox" | "deadbydaylight" | "robloxstudio" | "cyberpunk2077" => game.art.into(),
        art => format!("{SITE}/rpc/{art}.png"),
    }
}

fn activity(game: &'static Game, since: i64) -> Activity<'static> {
    Activity::new()
        .name(format!("{} with Azul", game.name))
        .details(format!("Clipping {}", game.name))
        .state("with Azul")
        .timestamps(Timestamps::new().start(since))
        .assets(
            Assets::new()
                .large_image(art(game))
                .large_text(game.name)
                .small_image("logo")
                .small_text("Azul")
                .small_url(SITE),
        )
}
