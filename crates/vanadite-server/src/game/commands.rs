//! Console and player commands.
//!
//! There is no permission system yet, so players can only use informational commands; all
//! administrative commands are console-only.

use vanadite_packets::play as p;
use vanadite_protocol::nbt::Text;

use super::Game;
use crate::config::GameMode;

const CONSOLE_HELP: &[(&str, &str)] = &[
    ("help", "show this list"),
    ("list", "list online players"),
    ("tps", "ticks per second and milliseconds per tick"),
    ("status", "tick, region, thread and chunk statistics"),
    ("say <message>", "broadcast a message"),
    ("gamemode <mode> <player>", "change a player's game mode"),
    ("kick <player> [reason]", "disconnect a player"),
    ("save", "save the world now"),
    ("stop", "save and stop the server"),
];

const PLAYER_HELP: &[(&str, &str)] = &[
    ("help", "show this list"),
    ("list", "list online players"),
    ("tps", "server performance"),
    ("status", "server statistics"),
];

impl Game {
    pub(super) fn console_command(&mut self, line: &str) {
        let line = line.trim().trim_start_matches('/');
        if line.is_empty() {
            return;
        }
        for out in self.execute(line, None) {
            tracing::info!("{out}");
        }
    }

    pub(super) fn player_command(&mut self, entity_id: i32, line: &str) {
        let Some(name) = self
            .players
            .iter()
            .find(|p| p.entity_id == entity_id)
            .map(|p| p.profile.name.clone())
        else {
            return;
        };
        tracing::info!("{name} issued server command: /{line}");
        let output = self.execute(line, Some(entity_id));
        if let Some(player) = self.players.iter_mut().find(|p| p.entity_id == entity_id) {
            for out in output {
                player.send(&p::SystemChat {
                    content: Text::plain(out).into(),
                    overlay: false,
                });
            }
        }
    }

    fn execute(&mut self, line: &str, player: Option<i32>) -> Vec<String> {
        let mut parts = line.split_whitespace();
        let cmd = parts.next().unwrap_or_default().to_ascii_lowercase();
        let args: Vec<&str> = parts.collect();
        let console = player.is_none();
        match cmd.as_str() {
            "help" | "?" => {
                let list = if console { CONSOLE_HELP } else { PLAYER_HELP };
                list.iter()
                    .map(|(c, d)| format!("{}{c} - {d}", if console { "" } else { "/" }))
                    .collect()
            }
            "list" => {
                let names: Vec<&str> = self
                    .players
                    .iter()
                    .map(|p| p.profile.name.as_str())
                    .collect();
                vec![format!(
                    "There are {} of a max of {} players online: {}",
                    names.len(),
                    self.shared.config.server.max_players,
                    names.join(", ")
                )]
            }
            "tps" => vec![format!(
                "TPS: {:.2}  MSPT: {:.2} avg, {:.2} max (last 100 ticks)",
                self.metrics.tps(),
                self.metrics.mspt(),
                self.metrics.max_mspt()
            )],
            "status" => {
                let r = &self.metrics.last_regions;
                vec![
                    format!(
                        "TPS {:.2}, MSPT {:.2}",
                        self.metrics.tps(),
                        self.metrics.mspt()
                    ),
                    format!(
                        "Regions: {} with {} players; slowest {:.2} ms, sum {:.2} ms",
                        r.regions,
                        r.players,
                        r.slowest.as_secs_f64() * 1000.0,
                        r.total.as_secs_f64() * 1000.0
                    ),
                    format!(
                        "Threads: {} region workers, {} chunk workers",
                        self.executor.threads(),
                        self.chunk_pool.current_num_threads()
                    ),
                    format!(
                        "Chunks: {} loaded, {} generating, {} failed",
                        self.world.chunks().len(),
                        self.in_flight.len(),
                        self.failed.len()
                    ),
                ]
            }
            _ if !console => vec![format!(
                "Unknown or restricted command: /{cmd}. Type /help for a list."
            )],
            "stop" => {
                self.stop = true;
                vec!["Stopping the server".into()]
            }
            "save" | "save-all" => {
                self.save(vanadite_world::SaveScope::All);
                vec!["Saving the world in the background".into()]
            }
            "say" if !args.is_empty() => {
                let msg = Text::colored(format!("[Server] {}", args.join(" ")), "light_purple");
                self.broadcast(&p::SystemChat {
                    content: msg.into(),
                    overlay: false,
                });
                vec![format!("[Server] {}", args.join(" "))]
            }
            "kick" if !args.is_empty() => {
                let reason = if args.len() > 1 {
                    args[1..].join(" ")
                } else {
                    "Kicked by an operator".into()
                };
                match self
                    .players
                    .iter_mut()
                    .find(|p| p.profile.name.eq_ignore_ascii_case(args[0]))
                {
                    Some(p) => {
                        p.kick(Text::plain(reason.clone()));
                        vec![format!("Kicked {}: {reason}", p.profile.name)]
                    }
                    None => vec![format!("No player named {}", args[0])],
                }
            }
            "gamemode" if args.len() == 2 => {
                let Some(mode) = GameMode::parse(args[0]) else {
                    return vec![format!("Unknown game mode {}", args[0])];
                };
                self.set_game_mode(args[1], mode)
            }
            _ => vec![format!(
                "Unknown command or wrong arguments: {line}. Type help for a list."
            )],
        }
    }

    fn set_game_mode(&mut self, name: &str, mode: GameMode) -> Vec<String> {
        let Some(player) = self
            .players
            .iter_mut()
            .find(|p| p.profile.name.eq_ignore_ascii_case(name))
        else {
            return vec![format!("No player named {name}")];
        };
        player.game_mode = mode;
        player.send(&p::GameEvent {
            event: p::game_event::CHANGE_GAME_MODE,
            value: f32::from(mode.id()),
        });
        let abilities = player.abilities_packet();
        player.send(&abilities);
        let entry = Self::info_entry(player);
        let player_name = player.profile.name.clone();
        self.broadcast(&p::PlayerInfoUpdate {
            actions: p::info_action::UPDATE_GAME_MODE,
            entries: vec![entry],
        });
        vec![format!("Set {player_name}'s game mode to {}", mode.name())]
    }
}
