use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use discord_rich_presence::activity::{Activity, Assets, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
use unravel_core::config::Game;

const CLIENT_ID: &str = "1580608893191725078";
const REPO: &str = "https://github.com/cerebrite/unravel";

pub struct Presence(Sender<Option<&'static Game>>);

impl Presence {
    pub fn start() -> Self {
        let (sender, receiver) = channel::<Option<&'static Game>>();
        std::thread::Builder::new()
            .name("unravel-discord".into())
            .spawn(move || {
                let mut client = DiscordIpcClient::new(CLIENT_ID);
                let (mut connected, mut dirty) = (false, false);
                let (mut game, mut since) = (None::<&'static Game>, 0);
                loop {
                    match receiver.recv_timeout(Duration::from_secs(15)) {
                        Ok(next) => {
                            if next.map(|g| g.process) != game.map(|g| g.process) {
                                since = now();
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
        Self(sender)
    }

    pub fn show(&self, game: Option<&'static Game>) {
        let _ = self.0.send(game);
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn activity(game: &'static Game, since: i64) -> Activity<'static> {
    Activity::new()
        .name(format!("{} with Unravel", game.name))
        .details(format!("Clipping {}", game.name))
        .state("with Unravel")
        .timestamps(Timestamps::new().start(since))
        .assets(
            Assets::new()
                .large_image(game.art)
                .large_text(game.name)
                .small_image("logo")
                .small_text("Unravel")
                .small_url(REPO),
        )
}
