//! Built-in commands for the console and players.
//!
//! Every command has a permission node `vanadite.command.<name>` and a default operator level
//! (as in the reference server). Players only see, complete and run commands they may use; the
//! console may run everything. The syntax tree sent to clients is defined next to each command,
//! so tab completion and execution stay in sync.

use std::collections::HashMap;

use vanadite_packets::play as p;
use vanadite_protocol::nbt::Text;
use vanadite_protocol::{Position, Uuid};

use super::Game;
use super::command_tree::{Arg, Node, arg, lit};
use crate::access::MAX_LEVEL;
use crate::config::GameMode;

/// Who runs a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender {
    Console,
    /// A player, by entity id.
    Player(i32),
}

/// One built-in command.
struct Spec {
    name: &'static str,
    aliases: &'static [&'static str],
    /// Operator level needed unless a permission node decides.
    level: u8,
    usage: &'static str,
    description: &'static str,
    tree: fn(&str) -> Node,
}

const PLAYERS: Arg = Arg::Entity {
    single: false,
    players: true,
};
const ONE_ENTITY: Arg = Arg::Entity {
    single: true,
    players: false,
};
const ENTITIES: Arg = Arg::Entity {
    single: false,
    players: false,
};

fn specs() -> &'static [Spec] {
    &[
        Spec {
            name: "help",
            aliases: &["?"],
            level: 0,
            usage: "/help [command]",
            description: "list commands or show the usage of one",
            tree: |n| lit(n).exec().then(arg("command", Arg::Word).exec()),
        },
        Spec {
            name: "list",
            aliases: &[],
            level: 0,
            usage: "/list",
            description: "list online players",
            tree: |n| lit(n).exec(),
        },
        Spec {
            name: "msg",
            aliases: &["tell", "w"],
            level: 0,
            usage: "/msg <targets> <message>",
            description: "send a private message",
            tree: |n| {
                lit(n).then(arg("targets", PLAYERS).then(arg("message", Arg::Message).exec()))
            },
        },
        Spec {
            name: "me",
            aliases: &[],
            level: 0,
            usage: "/me <action>",
            description: "describe an action in chat",
            tree: |n| lit(n).then(arg("action", Arg::Message).exec()),
        },
        Spec {
            name: "tps",
            aliases: &[],
            level: 0,
            usage: "/tps",
            description: "ticks per second and milliseconds per tick",
            tree: |n| lit(n).exec(),
        },
        Spec {
            name: "seed",
            aliases: &[],
            level: 2,
            usage: "/seed",
            description: "show the world seed",
            tree: |n| lit(n).exec(),
        },
        Spec {
            name: "gamemode",
            aliases: &[],
            level: 2,
            usage: "/gamemode <mode> [targets]",
            description: "change the game mode",
            tree: |n| {
                lit(n).then(
                    arg("gamemode", Arg::GameMode)
                        .exec()
                        .then(arg("target", PLAYERS).exec()),
                )
            },
        },
        Spec {
            name: "defaultgamemode",
            aliases: &[],
            level: 2,
            usage: "/defaultgamemode <mode>",
            description: "game mode of new players",
            tree: |n| lit(n).then(arg("gamemode", Arg::GameMode).exec()),
        },
        Spec {
            name: "teleport",
            aliases: &["tp"],
            level: 2,
            usage: "/tp <location> | <destination> | <targets> <location> | <targets> <destination>",
            description: "teleport players",
            tree: |n| {
                lit(n)
                    .then(arg("location", Arg::Vec3).exec())
                    .then(arg("destination", ONE_ENTITY).exec())
                    .then(
                        arg("targets", ENTITIES)
                            .then(arg("location", Arg::Vec3).exec())
                            .then(arg("destination", ONE_ENTITY).exec()),
                    )
            },
        },
        Spec {
            name: "give",
            aliases: &[],
            level: 2,
            usage: "/give <targets> <item> [count]",
            description: "give items",
            tree: |n| {
                lit(n).then(
                    arg("targets", PLAYERS).then(
                        arg("item", Arg::Item).exec().then(
                            arg(
                                "count",
                                Arg::Integer {
                                    min: Some(1),
                                    max: None,
                                },
                            )
                            .exec(),
                        ),
                    ),
                )
            },
        },
        Spec {
            name: "clear",
            aliases: &[],
            level: 2,
            usage: "/clear [targets] [item]",
            description: "clear inventories",
            tree: |n| {
                lit(n).exec().then(
                    arg("targets", PLAYERS)
                        .exec()
                        .then(arg("item", Arg::Item).exec()),
                )
            },
        },
        Spec {
            name: "summon",
            aliases: &[],
            level: 2,
            usage: "/summon <entity> [x y z]",
            description: "spawn a supported mob",
            tree: |n| {
                let mut node = lit(n);
                for name in super::mobs::SPECIES {
                    node = node.then(
                        lit(name.trim_start_matches("minecraft:"))
                            .exec()
                            .then(arg("position", Arg::Vec3).exec()),
                    );
                }
                node
            },
        },
        Spec {
            name: "weather",
            aliases: &[],
            level: 2,
            usage: "/weather <clear|rain|thunder> [duration]",
            description: "change overworld weather",
            tree: |n| {
                let mut node = lit(n);
                for kind in ["clear", "rain", "thunder"] {
                    node = node.then(
                        lit(kind)
                            .exec()
                            .then(arg("duration", Arg::Time { min: 1 }).exec()),
                    );
                }
                node
            },
        },
        Spec {
            name: "gamerule",
            aliases: &[],
            level: 2,
            usage: "/gamerule <rule> [true|false]",
            description: "read or change a world rule",
            tree: |n| {
                let mut node = lit(n);
                for name in [
                    "keep_inventory",
                    "natural_health_regeneration",
                    "advance_time",
                    "advance_weather",
                    "spawn_mobs",
                ] {
                    node = node.then(
                        lit(name)
                            .exec()
                            .then(lit("true").exec())
                            .then(lit("false").exec()),
                    );
                }
                node.then(
                    lit("random_tick_speed").exec().then(
                        arg(
                            "speed",
                            Arg::Integer {
                                min: Some(0),
                                max: Some(255),
                            },
                        )
                        .exec(),
                    ),
                )
            },
        },
        Spec {
            name: "kill",
            aliases: &[],
            level: 2,
            usage: "/kill [targets]",
            description: "kill selected players",
            tree: |n| lit(n).exec().then(arg("targets", PLAYERS).exec()),
        },
        Spec {
            name: "experience",
            aliases: &["xp"],
            level: 2,
            usage: "/experience <add|set|query> <targets> [amount] [points|levels]",
            description: "manage experience",
            tree: |n| {
                let units = |node: Node| node.then(lit("levels").exec()).then(lit("points").exec());
                let amount = |min| units(arg("amount", Arg::Integer { min, max: None }).exec());
                lit(n)
                    .then(lit("add").then(arg("targets", PLAYERS).then(amount(None))))
                    .then(lit("set").then(arg("targets", PLAYERS).then(amount(Some(0)))))
                    .then(lit("query").then(units(arg("targets", PLAYERS))))
            },
        },
        Spec {
            name: "enchant",
            aliases: &[],
            level: 2,
            usage: "/enchant <targets> <enchantment> [level]",
            description: "enchant held items",
            tree: |n| {
                lit(n).then(
                    arg("targets", PLAYERS).then(
                        arg("enchantment", Arg::Word).exec().then(
                            arg(
                                "level",
                                Arg::Integer {
                                    min: Some(1),
                                    max: Some(5),
                                },
                            )
                            .exec(),
                        ),
                    ),
                )
            },
        },
        Spec {
            name: "time",
            aliases: &[],
            level: 2,
            usage: "/time set <day|noon|night|midnight|time> | add <time> | query <daytime|gametime|day>",
            description: "change or show the time of day",
            tree: |n| {
                let mut set = lit("set");
                for word in ["day", "noon", "night", "midnight"] {
                    set = set.then(lit(word).exec());
                }
                let mut query = lit("query");
                for word in ["daytime", "gametime", "day"] {
                    query = query.then(lit(word).exec());
                }
                lit(n)
                    .then(set.then(arg("time", Arg::Time { min: 0 }).exec()))
                    .then(lit("add").then(arg("time", Arg::Time { min: 0 }).exec()))
                    .then(query)
            },
        },
        Spec {
            name: "say",
            aliases: &[],
            level: 2,
            usage: "/say <message>",
            description: "broadcast a message",
            tree: |n| lit(n).then(arg("message", Arg::Message).exec()),
        },
        Spec {
            name: "setworldspawn",
            aliases: &[],
            level: 2,
            usage: "/setworldspawn [pos]",
            description: "set the world spawn",
            tree: |n| lit(n).exec().then(arg("pos", Arg::Vec3).exec()),
        },
        Spec {
            name: "kick",
            aliases: &[],
            level: 3,
            usage: "/kick <targets> [reason]",
            description: "disconnect players",
            tree: |n| {
                lit(n).then(
                    arg("targets", PLAYERS)
                        .exec()
                        .then(arg("reason", Arg::Message).exec()),
                )
            },
        },
        Spec {
            name: "ban",
            aliases: &[],
            level: 3,
            usage: "/ban <targets> [reason]",
            description: "ban players",
            tree: |n| {
                lit(n).then(
                    arg("targets", Arg::GameProfile)
                        .exec()
                        .then(arg("reason", Arg::Message).exec()),
                )
            },
        },
        Spec {
            name: "ban-ip",
            aliases: &[],
            level: 3,
            usage: "/ban-ip <address|player> [reason]",
            description: "ban an IP address",
            tree: |n| {
                lit(n).then(
                    arg("target", Arg::Word)
                        .exec()
                        .then(arg("reason", Arg::Message).exec()),
                )
            },
        },
        Spec {
            name: "pardon",
            aliases: &[],
            level: 3,
            usage: "/pardon <player>",
            description: "lift a ban",
            tree: |n| lit(n).then(arg("targets", Arg::Word).exec()),
        },
        Spec {
            name: "pardon-ip",
            aliases: &[],
            level: 3,
            usage: "/pardon-ip <address>",
            description: "lift an IP ban",
            tree: |n| lit(n).then(arg("target", Arg::Word).exec()),
        },
        Spec {
            name: "banlist",
            aliases: &[],
            level: 3,
            usage: "/banlist [players|ips]",
            description: "list bans",
            tree: |n| {
                lit(n)
                    .exec()
                    .then(lit("players").exec())
                    .then(lit("ips").exec())
            },
        },
        Spec {
            name: "whitelist",
            aliases: &[],
            level: 3,
            usage: "/whitelist on|off|list|reload|add <player>|remove <player>",
            description: "manage the whitelist",
            tree: |n| {
                lit(n)
                    .then(lit("on").exec())
                    .then(lit("off").exec())
                    .then(lit("list").exec())
                    .then(lit("reload").exec())
                    .then(lit("add").then(arg("targets", Arg::GameProfile).exec()))
                    .then(lit("remove").then(arg("targets", Arg::GameProfile).exec()))
            },
        },
        Spec {
            name: "op",
            aliases: &[],
            level: 3,
            usage: "/op <targets>",
            description: "make players operators",
            tree: |n| lit(n).then(arg("targets", Arg::GameProfile).exec()),
        },
        Spec {
            name: "deop",
            aliases: &[],
            level: 3,
            usage: "/deop <targets>",
            description: "remove operator status",
            tree: |n| lit(n).then(arg("targets", Arg::GameProfile).exec()),
        },
        Spec {
            name: "vanadite",
            aliases: &[],
            level: 3,
            usage: "/vanadite version|status|reload",
            description: "server information; reload ops, permissions, bans and whitelist",
            tree: |n| {
                lit(n)
                    .then(lit("version").exec())
                    .then(lit("status").exec())
                    .then(lit("reload").exec())
            },
        },
        Spec {
            name: "plugins",
            aliases: &[],
            level: 2,
            usage: "/plugins",
            description: "list loaded plugins",
            tree: |n| lit(n).exec(),
        },
        Spec {
            name: "save-all",
            aliases: &[],
            level: 4,
            usage: "/save-all",
            description: "save the world now",
            tree: |n| lit(n).exec(),
        },
        Spec {
            name: "stop",
            aliases: &[],
            level: 4,
            usage: "/stop",
            description: "save and stop the server",
            tree: |n| lit(n).exec(),
        },
    ]
}

fn find_spec(name: &str) -> Option<&'static Spec> {
    specs().iter().find(|s| {
        s.name.eq_ignore_ascii_case(name) || s.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
    })
}

fn node(spec: &Spec) -> String {
    format!("vanadite.command.{}", spec.name)
}

type Out = Vec<Text>;

/// Players to move, destination and the rotation to use (`None` keeps their own).
type TeleportPlan = (Vec<usize>, (f64, f64, f64), Option<(f32, f32)>);

fn ok(text: impl Into<String>) -> Out {
    vec![Text::plain(text)]
}

fn err(text: impl Into<String>) -> Out {
    vec![Text::colored(text, "red")]
}

/// Parses one coordinate: absolute, or relative to `base` with `~`.
fn coordinate(token: &str, base: f64, center: bool) -> Result<f64, String> {
    if token.starts_with('^') {
        return Err("Local coordinates (^) are not supported yet".into());
    }
    if let Some(rest) = token.strip_prefix('~') {
        let offset = if rest.is_empty() {
            0.0
        } else {
            rest.parse::<f64>()
                .map_err(|_| format!("Invalid coordinate: {token}"))?
        };
        return Ok(base + offset);
    }
    let v: f64 = token
        .parse()
        .map_err(|_| format!("Invalid coordinate: {token}"))?;
    if !v.is_finite() || v.abs() > 3.0e7 {
        return Err(format!("Coordinate out of range: {token}"));
    }
    // Whole numbers are block coordinates and target the block centre, like the reference.
    Ok(if center && !token.contains('.') {
        v + 0.5
    } else {
        v
    })
}

fn position(tokens: &[&str], base: (f64, f64, f64)) -> Result<(f64, f64, f64), String> {
    let [x, y, z] = tokens else {
        return Err("Expected three coordinates".into());
    };
    Ok((
        coordinate(x, base.0, true)?,
        coordinate(y, base.1, false)?,
        coordinate(z, base.2, true)?,
    ))
}

fn looks_like_coordinate(token: &str) -> bool {
    token.starts_with(['~', '^', '-', '.']) || token.starts_with(|c: char| c.is_ascii_digit())
}

/// Ticks from a time argument: plain ticks, `s` seconds or `d` days.
fn ticks(token: &str) -> Result<i64, String> {
    let (number, scale) = match token.chars().last() {
        Some('t') => (&token[..token.len() - 1], 1.0),
        Some('s') => (&token[..token.len() - 1], 20.0),
        Some('d') => (&token[..token.len() - 1], 24000.0),
        _ => (token, 1.0),
    };
    let v: f64 = number
        .parse()
        .map_err(|_| format!("Invalid time: {token}"))?;
    let t = (v * scale).round();
    if !(0.0..=i32::MAX as f64).contains(&t) {
        return Err(format!("Invalid time: {token}"));
    }
    Ok(t as i64)
}

/// Resolves an item argument such as `stone` or `minecraft:stone`.
fn item(token: &str) -> Result<(i32, String), String> {
    if token.contains(['[', '{']) {
        return Err("Item components are not supported yet".into());
    }
    let name = if token.contains(':') {
        token.to_ascii_lowercase()
    } else {
        format!("minecraft:{}", token.to_ascii_lowercase())
    };
    match vanadite_data::static_registry_id("minecraft:item", &name) {
        Some(id) if name != "minecraft:air" => Ok((id as i32, name)),
        _ => Err(format!("Unknown item '{token}'")),
    }
}

impl Game {
    pub(super) fn console_command(&mut self, line: &str) {
        let line = line.trim().trim_start_matches('/');
        if line.is_empty() {
            return;
        }
        for out in self.execute(line, Sender::Console) {
            tracing::info!("{}", out.to_plain());
        }
    }

    pub(super) fn player_command(&mut self, entity_id: i32, line: &str) {
        let Some(i) = self.index_of(entity_id) else {
            return;
        };
        tracing::info!(
            "{} issued server command: /{line}",
            self.players[i].profile.name
        );
        let output = self.execute(line, Sender::Player(entity_id));
        if let Some(i) = self.index_of(entity_id) {
            for out in output {
                self.players[i].send(&p::SystemChat {
                    content: out.into(),
                    overlay: false,
                });
            }
        }
    }

    fn index_of(&self, entity_id: i32) -> Option<usize> {
        self.players.iter().position(|p| p.entity_id == entity_id)
    }

    fn sender_name(&self, sender: Sender) -> String {
        match sender {
            Sender::Console => "Server".into(),
            Sender::Player(id) => self
                .index_of(id)
                .map_or_else(|| "?".into(), |i| self.players[i].profile.name.clone()),
        }
    }

    fn sender_pos(&self, sender: Sender) -> (f64, f64, f64) {
        match sender.player().and_then(|id| self.index_of(id)) {
            Some(i) => self.players[i].pos,
            None => {
                let s = self.level.spawn;
                (f64::from(s.0) + 0.5, f64::from(s.1), f64::from(s.2) + 0.5)
            }
        }
    }

    fn may_use(&self, sender: Sender, spec: &Spec) -> bool {
        let Sender::Player(id) = sender else {
            return true;
        };
        self.index_of(id).is_some_and(|i| {
            let p = &self.players[i];
            self.shared
                .access
                .read()
                .allows(p.profile.id, &p.profile.name, &node(spec), spec.level)
        })
    }

    /// Whether a player may use a permission-checked action such as the F3+F4 switcher.
    pub(super) fn may_use_command(&self, entity_id: i32, name: &str) -> bool {
        find_spec(name).is_some_and(|s| self.may_use(Sender::Player(entity_id), s))
    }

    /// Plugin commands, without names taken by built-in commands.
    fn plugin_commands(&self) -> Vec<vanadite_plugins::PluginCommand> {
        let mut list = self
            .plugins
            .as_ref()
            .map(|h| h.commands())
            .unwrap_or_default();
        for c in &mut list {
            c.spec.aliases.retain(|a| find_spec(a).is_none());
        }
        list.retain(|c| find_spec(&c.spec.name).is_none());
        list
    }

    fn may_use_plugin(&self, sender: Sender, spec: &vanadite_plugins::CommandSpec) -> bool {
        let Sender::Player(id) = sender else {
            return true;
        };
        self.index_of(id).is_some_and(|i| {
            let p = &self.players[i];
            self.shared.access.read().allows(
                p.profile.id,
                &p.profile.name,
                &spec.permission,
                spec.level,
            )
        })
    }

    fn run_plugin_command(&mut self, sender: Sender, name: &str, args: &[&str]) -> Option<Out> {
        let command = self
            .plugin_commands()
            .into_iter()
            .find(|c| c.spec.name == name || c.spec.aliases.iter().any(|a| a == name))?;
        if !self.may_use_plugin(sender, &command.spec) {
            return None;
        }
        let args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
        let lines = self.plugin_command(sender.player(), &command.spec.name, &args)?;
        Some(lines.into_iter().map(Text::plain).collect())
    }

    /// Sends a player the commands it may use and its operator level (for F3+F4 and the like).
    pub(super) fn send_command_tree(&mut self, i: usize) {
        let sender = Sender::Player(self.players[i].entity_id);
        let mut nodes = Vec::new();
        for spec in specs() {
            if self.may_use(sender, spec) {
                nodes.push((spec.tree)(spec.name));
                for alias in spec.aliases {
                    nodes.push((spec.tree)(alias));
                }
            }
        }
        for command in self.plugin_commands() {
            if self.may_use_plugin(sender, &command.spec) {
                for name in std::iter::once(&command.spec.name).chain(&command.spec.aliases) {
                    nodes.push(lit(name).exec().then(arg("args", Arg::Greedy).exec()));
                }
            }
        }
        let packet = super::command_tree::packet(&nodes);
        let (id, name) = {
            let p = &self.players[i];
            (p.profile.id, p.profile.name.clone())
        };
        let level = {
            let access = self.shared.access.read();
            let mut level = access.op_level(id);
            // The client only offers F3+F4 from level 2; grant it to players allowed /gamemode.
            if level < 2 && access.allows(id, &name, "vanadite.command.gamemode", 2) {
                level = 2;
            }
            level
        };
        let player = &mut self.players[i];
        player.op_level = level;
        player.send(&packet);
        player.send(&p::EntityEvent {
            entity_id: player.entity_id,
            event: p::entity_event::PERMISSION_LEVEL_ALL + level,
        });
    }

    fn refresh_permissions(&mut self, id: Uuid) {
        if let Some(i) = self.players.iter().position(|p| p.profile.id == id) {
            self.send_command_tree(i);
        }
    }

    /// Players chosen by a selector (`@a`, `@p`, `@r`, `@s`, `@e`) or a name.
    fn select(&self, sender: Sender, token: &str) -> Result<Vec<usize>, String> {
        let alive: Vec<usize> = (0..self.players.len())
            .filter(|&i| self.players[i].removed.is_none())
            .collect();
        let found = if let Some(sel) = token.strip_prefix('@') {
            if sel.len() != 1 {
                return Err("Selector arguments are not supported yet".into());
            }
            match sel {
                "a" | "e" => alive,
                "s" => match sender.player().and_then(|id| self.index_of(id)) {
                    Some(i) => vec![i],
                    None => return Err("A player is required to run this command here".into()),
                },
                "p" => {
                    let o = self.sender_pos(sender);
                    let dist = |i: usize| {
                        let p = self.players[i].pos;
                        (p.0 - o.0).powi(2) + (p.1 - o.1).powi(2) + (p.2 - o.2).powi(2)
                    };
                    alive
                        .into_iter()
                        .min_by(|&a, &b| dist(a).total_cmp(&dist(b)))
                        .into_iter()
                        .collect()
                }
                "r" => {
                    if alive.is_empty() {
                        Vec::new()
                    } else {
                        let pick = (self.level.game_time as usize).wrapping_mul(2_654_435_761)
                            % alive.len();
                        vec![alive[pick]]
                    }
                }
                _ => return Err(format!("Unknown selector type '@{sel}'")),
            }
        } else {
            alive
                .into_iter()
                .filter(|&i| self.players[i].profile.name.eq_ignore_ascii_case(token))
                .collect()
        };
        if found.is_empty() {
            Err("No player was found".into())
        } else {
            Ok(found)
        }
    }

    fn select_one(&self, sender: Sender, token: &str) -> Result<usize, String> {
        let found = self.select(sender, token)?;
        match found[..] {
            [one] => Ok(one),
            _ => Err(
                "Only one player is allowed, but the provided selector allows more than one".into(),
            ),
        }
    }

    /// Profiles for commands that also work on offline players (op, ban, whitelist).
    fn profiles(&self, sender: Sender, token: &str) -> Result<Vec<(Uuid, String)>, String> {
        if token.starts_with('@') {
            return Ok(self
                .select(sender, token)?
                .into_iter()
                .map(|i| {
                    (
                        self.players[i].profile.id,
                        self.players[i].profile.name.clone(),
                    )
                })
                .collect());
        }
        if let Some(p) = self
            .players
            .iter()
            .find(|p| p.profile.name.eq_ignore_ascii_case(token))
        {
            return Ok(vec![(p.profile.id, p.profile.name.clone())]);
        }
        if let Some((id, name)) = self.known_players.get(&token.to_ascii_lowercase()) {
            return Ok(vec![(*id, name.clone())]);
        }
        let offline = !self.shared.config.server.online_mode
            && self.shared.config.proxy.mode == crate::config::ProxyMode::None;
        if offline && crate::auth::valid_name(token) {
            return Ok(vec![(crate::auth::offline_uuid(token), token.to_string())]);
        }
        Err(format!(
            "Unknown player '{token}'. Players must have joined this server once."
        ))
    }

    fn execute(&mut self, line: &str, sender: Sender) -> Out {
        let mut parts = line.split_whitespace();
        let cmd = parts.next().unwrap_or_default().to_ascii_lowercase();
        let args: Vec<&str> = parts.collect();
        let rest = |from: usize| {
            line.split_whitespace()
                .skip(from + 1)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let Some(spec) = find_spec(&cmd).filter(|s| self.may_use(sender, s)) else {
            if find_spec(&cmd).is_none()
                && let Some(out) = self.run_plugin_command(sender, &cmd, &args)
            {
                return out;
            }
            return err(format!(
                "Unknown or restricted command: /{cmd}. Type /help for a list."
            ));
        };
        let usage = || err(format!("Usage: {}", spec.usage));
        match (spec.name, args.as_slice()) {
            ("help", []) => {
                let mut out: Out = specs()
                    .iter()
                    .filter(|s| self.may_use(sender, s))
                    .map(|s| Text::plain(format!("{} - {}", s.usage, s.description)))
                    .collect();
                for c in self.plugin_commands() {
                    if self.may_use_plugin(sender, &c.spec) {
                        out.push(Text::plain(format!(
                            "{} - {}",
                            c.spec.usage, c.spec.description
                        )));
                    }
                }
                out
            }
            ("help", [name]) => match find_spec(name).filter(|s| self.may_use(sender, s)) {
                Some(s) => ok(format!("{} - {}", s.usage, s.description)),
                None => err(format!("Unknown command: {name}")),
            },
            ("list", []) => {
                let names: Vec<&str> = self
                    .players
                    .iter()
                    .map(|p| p.profile.name.as_str())
                    .collect();
                ok(format!(
                    "There are {} of a max of {} players online: {}",
                    names.len(),
                    self.shared.config.server.max_players,
                    names.join(", ")
                ))
            }
            ("msg", [target, _, ..]) => {
                let targets = match self.select(sender, target) {
                    Ok(t) => t,
                    Err(e) => return err(e),
                };
                let from = self.sender_name(sender);
                let message = rest(1);
                let mut out = Vec::new();
                for i in targets {
                    let to = self.players[i].profile.name.clone();
                    self.players[i].send(&p::SystemChat {
                        content: Text::colored(
                            format!("{from} whispers to you: {message}"),
                            "gray",
                        )
                        .into(),
                        overlay: false,
                    });
                    out.push(Text::colored(
                        format!("You whisper to {to}: {message}"),
                        "gray",
                    ));
                }
                out
            }
            ("me", [_, ..]) => {
                let text = format!("* {} {}", self.sender_name(sender), rest(0));
                tracing::info!(target: "chat", "{text}");
                self.broadcast(&p::SystemChat {
                    content: Text::plain(text).into(),
                    overlay: false,
                });
                Vec::new()
            }
            ("tps", []) => ok(format!(
                "TPS: {:.2}  MSPT: {:.2} avg, {:.2} max (last 100 ticks)",
                self.metrics.tps(),
                self.metrics.mspt(),
                self.metrics.max_mspt()
            )),
            ("seed", []) => ok(format!("Seed: [{}]", self.level.seed)),
            ("gamemode", [mode, targets @ ..]) if targets.len() <= 1 => {
                let Some(mode) = GameMode::parse(mode) else {
                    return err(format!("Unknown game mode '{mode}'"));
                };
                let chosen = match targets.first() {
                    Some(t) => self.select(sender, t),
                    None => self.select(sender, "@s"),
                };
                match chosen {
                    Ok(list) => list
                        .into_iter()
                        .map(|i| Text::plain(self.change_game_mode(i, mode)))
                        .collect(),
                    Err(e) => err(e),
                }
            }
            ("defaultgamemode", [mode]) => match GameMode::parse(mode) {
                Some(mode) => {
                    self.default_game_mode = mode;
                    ok(format!("The default game mode is now {}", mode.name()))
                }
                None => err(format!("Unknown game mode '{mode}'")),
            },
            ("teleport", args) => self.teleport(sender, args),
            ("give", [targets, item_token, count @ ..]) if count.len() <= 1 => {
                let (item, name) = match item(item_token) {
                    Ok(i) => i,
                    Err(e) => return err(e),
                };
                let max_stack = i32::from(vanadite_data::item_max_stack(item).unwrap_or(64));
                let count = match count.first().map(|c| c.parse::<i32>()) {
                    None => 1,
                    Some(Ok(c)) if (1..=max_stack * 100).contains(&c) => c,
                    Some(_) => {
                        return err(format!("Count must be between 1 and {}", max_stack * 100));
                    }
                };
                let targets = match self.select(sender, targets) {
                    Ok(t) => t,
                    Err(e) => return err(e),
                };
                let mut out = Vec::new();
                for i in targets {
                    let left =
                        self.players[i].give(super::player::Item::new(item), count, max_stack);
                    let who = self.players[i].profile.name.clone();
                    out.push(Text::plain(format!(
                        "Gave {} [{name}] to {who}",
                        count - left
                    )));
                    if left > 0 {
                        out.push(Text::colored(
                            format!("{left} did not fit into {who}'s inventory"),
                            "red",
                        ));
                    }
                }
                out
            }
            ("clear", rest_args) if rest_args.len() <= 2 => {
                let filter = match rest_args.get(1).map(|t| item(t)) {
                    Some(Ok((id, _))) => Some(id),
                    Some(Err(e)) => return err(e),
                    None => None,
                };
                let targets = match self.select(sender, rest_args.first().copied().unwrap_or("@s"))
                {
                    Ok(t) => t,
                    Err(e) => return err(e),
                };
                targets
                    .into_iter()
                    .map(|i| {
                        let n = self.players[i].clear(filter);
                        Text::plain(format!(
                            "Removed {n} item(s) from {}",
                            self.players[i].profile.name
                        ))
                    })
                    .collect()
            }
            ("summon", [kind, coords @ ..]) => {
                let name = format!(
                    "minecraft:{}",
                    kind.strip_prefix("minecraft:").unwrap_or(kind)
                );
                let base = self.sender_pos(sender);
                let pos = if coords.is_empty() {
                    base
                } else {
                    match position(coords, base) {
                        Ok(v) => v,
                        Err(e) => return err(e),
                    }
                };
                if self.summon_mob(&name, pos) {
                    ok(format!("Summoned {name}"))
                } else {
                    err("Unsupported mob or unloaded position")
                }
            }
            ("weather", [kind, duration @ ..]) if duration.len() <= 1 => {
                let state = match *kind {
                    "clear" => 0,
                    "rain" => 1,
                    "thunder" => 2,
                    _ => return usage(),
                };
                let duration = match duration.first() {
                    None => None,
                    Some(token) => match ticks(token) {
                        Ok(v) if v > 0 => Some(v as i32),
                        _ => return usage(),
                    },
                };
                self.set_weather(state, duration);
                ok(format!("Weather set to {kind}"))
            }
            ("gamerule", [key, values @ ..]) if values.len() <= 1 => {
                if matches!(
                    *key,
                    "random_tick_speed" | "minecraft:random_tick_speed" | "randomTickSpeed"
                ) {
                    if let Some(value) = values.first() {
                        let Ok(speed) = value.parse::<u8>() else {
                            return usage();
                        };
                        self.level.random_tick_speed = speed;
                    }
                    return ok(format!("{key} = {}", self.level.random_tick_speed));
                }
                let rule = match key.strip_prefix("minecraft:").unwrap_or(key) {
                    "keep_inventory" | "keepInventory" => &mut self.level.keep_inventory,
                    "natural_health_regeneration" | "naturalRegeneration" => {
                        &mut self.level.natural_regeneration
                    }
                    "advance_time" | "doDaylightCycle" => &mut self.level.daylight_cycle,
                    "advance_weather" | "doWeatherCycle" => &mut self.level.advance_weather,
                    "spawn_mobs" | "doMobSpawning" => &mut self.level.spawn_mobs,
                    _ => return err("Unknown game rule"),
                };
                if let Some(value) = values.first() {
                    let Ok(value) = value.parse::<bool>() else {
                        return usage();
                    };
                    *rule = value;
                }
                let line = format!("{key} = {rule}");
                if !values.is_empty() {
                    self.broadcast_time()
                }
                ok(line)
            }
            ("kill", targets) if targets.len() <= 1 => {
                let list = match self.select(sender, targets.first().copied().unwrap_or("@s")) {
                    Ok(t) => t,
                    Err(e) => return err(e),
                };
                let mut lines = vec![];
                for i in list {
                    let pl = &mut self.players[i];
                    if pl.hurt(f32::MAX, "minecraft:generic_kill", None) {
                        lines.push(Text::plain(format!("Killed {}", pl.profile.name)));
                    }
                }
                lines
            }
            ("experience", [op, targets, params @ ..]) => {
                use super::experience::{level_start, split};
                let (amount, units) = match (*op, params) {
                    ("query", [u]) => (0, *u),
                    ("add" | "set", [value, rest @ ..]) if rest.len() <= 1 => {
                        let Ok(n) = value.parse::<i32>() else {
                            return usage();
                        };
                        if n < 0 && *op == "set" {
                            return usage();
                        }
                        (n, rest.first().copied().unwrap_or("points"))
                    }
                    _ => return usage(),
                };
                if !matches!(units, "levels" | "points") {
                    return usage();
                }
                let list = match self.select(sender, targets) {
                    Ok(t) => t,
                    Err(e) => return err(e),
                };
                let mut lines = vec![];
                for i in list {
                    let pl = &mut self.players[i];
                    let (l, p, needed) = split(pl.experience);
                    if *op != "query" {
                        let total = if units == "levels" {
                            let new = if *op == "set" {
                                amount as u32
                            } else {
                                l.saturating_add_signed(amount)
                            };
                            let start = level_start(new);
                            let span = level_start(new.saturating_add(1)) - start;
                            if amount < 0 && amount.unsigned_abs() > l {
                                0
                            } else {
                                start + span * u64::from(p) / u64::from(needed)
                            }
                        } else if *op == "set" {
                            if amount as u32 >= needed {
                                lines.push(Text::colored("Too many points for this level", "red"));
                                continue;
                            }
                            level_start(l) + amount as u64
                        } else {
                            u64::from(pl.experience.saturating_add_signed(amount))
                        };
                        pl.experience = total.min(i32::MAX as u64) as u32;
                        pl.send_experience();
                    }
                    let (lvl, pts, _) = split(pl.experience);
                    let value = if units == "points" { pts } else { lvl };
                    lines.push(Text::plain(format!(
                        "{} has {value} {units}",
                        pl.profile.name
                    )));
                }
                lines
            }
            ("enchant", [targets, name, amount @ ..]) if amount.len() <= 1 => {
                let list = match self.select(sender, targets) {
                    Ok(t) => t,
                    Err(e) => return err(e),
                };
                let Ok(level) = amount.first().copied().unwrap_or("1").parse::<u8>() else {
                    return usage();
                };
                let name = format!(
                    "minecraft:{}",
                    name.strip_prefix("minecraft:").unwrap_or(name)
                );
                let mut lines = vec![];
                for i in list {
                    let pl = &mut self.players[i];
                    let slot = pl.hand_slot(0);
                    if let Some((item, 1)) = &mut pl.inventory[slot]
                        && item.apply_enchantment(&name, level)
                    {
                        pl.send_slots(&[slot]);
                        lines.push(Text::plain(format!(
                            "Enchanted {}'s held item",
                            pl.profile.name
                        )));
                    } else {
                        lines.push(Text::colored("Cannot apply that enchantment", "red"));
                    }
                }
                lines
            }
            ("time", ["set", value]) => {
                let t = match *value {
                    "day" => 1000,
                    "noon" => 6000,
                    "night" => 13000,
                    "midnight" => 18000,
                    other => match ticks(other) {
                        Ok(t) => t,
                        Err(e) => return err(e),
                    },
                };
                self.level.day_time = t;
                self.broadcast_time();
                ok(format!("Set the time to {t}"))
            }
            ("time", ["add", value]) => match ticks(value) {
                Ok(t) => {
                    self.level.day_time += t;
                    self.broadcast_time();
                    ok(format!(
                        "Set the time to {}",
                        self.level.day_time.rem_euclid(24000)
                    ))
                }
                Err(e) => err(e),
            },
            ("time", ["query", what]) => match *what {
                "daytime" => ok(format!(
                    "The time is {}",
                    self.level.day_time.rem_euclid(24000)
                )),
                "gametime" => ok(format!("The time is {}", self.level.game_time)),
                "day" => ok(format!(
                    "The time is {}",
                    self.level.day_time.div_euclid(24000)
                )),
                _ => usage(),
            },
            ("say", [_, ..]) => {
                let text = format!("[{}] {}", self.sender_name(sender), rest(0));
                tracing::info!(target: "chat", "{text}");
                self.broadcast(&p::SystemChat {
                    content: Text::plain(text).into(),
                    overlay: false,
                });
                Vec::new()
            }
            ("setworldspawn", args) if args.is_empty() || args.len() == 3 => {
                let base = self.sender_pos(sender);
                let pos = if args.is_empty() {
                    base
                } else {
                    match position(args, base) {
                        Ok(p) => p,
                        Err(e) => return err(e),
                    }
                };
                let spawn = (
                    pos.0.floor() as i32,
                    pos.1.floor() as i32,
                    pos.2.floor() as i32,
                );
                self.level.spawn = spawn;
                self.broadcast(&p::SetDefaultSpawnPosition {
                    dimension: super::OVERWORLD.into(),
                    pos: Position::new(spawn.0, spawn.1, spawn.2),
                    yaw: 0.0,
                    pitch: 0.0,
                });
                ok(format!(
                    "Set the world spawn point to {} {} {}",
                    spawn.0, spawn.1, spawn.2
                ))
            }
            ("kick", [targets, ..]) => {
                let reason = if args.len() > 1 {
                    rest(1)
                } else {
                    "Kicked by an operator".into()
                };
                match self.select(sender, targets) {
                    Ok(list) => list
                        .into_iter()
                        .map(|i| {
                            self.players[i].kick(Text::plain(reason.clone()));
                            Text::plain(format!(
                                "Kicked {}: {reason}",
                                self.players[i].profile.name
                            ))
                        })
                        .collect(),
                    Err(e) => err(e),
                }
            }
            ("ban", [targets, ..]) => {
                let reason = if args.len() > 1 {
                    rest(1)
                } else {
                    String::new()
                };
                let profiles = match self.profiles(sender, targets) {
                    Ok(p) => p,
                    Err(e) => return err(e),
                };
                let source = self.sender_name(sender);
                let mut out = Vec::new();
                {
                    let mut access = self.shared.access.write();
                    for (id, name) in &profiles {
                        if access.ban(*id, name, &reason, &source) {
                            out.push(Text::plain(format!(
                                "Banned {name}{}",
                                reason_suffix(&reason)
                            )));
                        } else {
                            out.push(Text::colored(format!("{name} is already banned"), "red"));
                        }
                    }
                    if let Err(e) = access.save_bans() {
                        out.push(Text::colored(format!("Could not save bans: {e}"), "red"));
                    }
                }
                let message = format!("You are banned from this server.{}", reason_line(&reason));
                for (id, _) in profiles {
                    if let Some(p) = self.players.iter_mut().find(|p| p.profile.id == id) {
                        p.kick(Text::plain(message.clone()));
                    }
                }
                out
            }
            ("ban-ip", [target, ..]) => {
                let reason = if args.len() > 1 {
                    rest(1)
                } else {
                    String::new()
                };
                let ip = match self
                    .players
                    .iter()
                    .find(|p| p.profile.name.eq_ignore_ascii_case(target))
                {
                    Some(p) => p.address.clone(),
                    None if target.parse::<std::net::IpAddr>().is_ok() => (*target).to_string(),
                    None => return err(format!("Invalid IP address or unknown player '{target}'")),
                };
                let source = self.sender_name(sender);
                let mut out = Vec::new();
                {
                    let mut access = self.shared.access.write();
                    if access.ban_ip(&ip, &reason, &source) {
                        out.push(Text::plain(format!(
                            "Banned IP {ip}{}",
                            reason_suffix(&reason)
                        )));
                    } else {
                        out.push(Text::colored(format!("{ip} is already banned"), "red"));
                    }
                    if let Err(e) = access.save_bans() {
                        out.push(Text::colored(format!("Could not save bans: {e}"), "red"));
                    }
                }
                let message = format!(
                    "Your IP address is banned from this server.{}",
                    reason_line(&reason)
                );
                for p in self.players.iter_mut().filter(|p| p.address == ip) {
                    p.kick(Text::plain(message.clone()));
                }
                out
            }
            ("pardon", [name]) => {
                let mut access = self.shared.access.write();
                let out = match access.pardon(name) {
                    Some(b) => ok(format!("Unbanned {}", b.name)),
                    None => return err(format!("{name} is not banned")),
                };
                save_result(out, access.save_bans())
            }
            ("pardon-ip", [ip]) => {
                let mut access = self.shared.access.write();
                if !access.pardon_ip(ip) {
                    return err(format!("{ip} is not banned"));
                }
                save_result(ok(format!("Unbanned IP {ip}")), access.save_bans())
            }
            ("banlist", kind) if kind.len() <= 1 => {
                let access = self.shared.access.read();
                let mut out = Vec::new();
                let which = kind.first().copied().unwrap_or("");
                if which != "ips" {
                    out.push(Text::plain(format!(
                        "There are {} banned player(s):",
                        access.bans.player.len()
                    )));
                    for b in &access.bans.player {
                        out.push(Text::plain(format!(
                            "{} was banned by {}{}",
                            b.name,
                            b.source,
                            reason_suffix(&b.reason)
                        )));
                    }
                }
                if which != "players" {
                    out.push(Text::plain(format!(
                        "There are {} banned IP address(es):",
                        access.bans.ip.len()
                    )));
                    for b in &access.bans.ip {
                        out.push(Text::plain(format!(
                            "{} was banned by {}{}",
                            b.ip,
                            b.source,
                            reason_suffix(&b.reason)
                        )));
                    }
                }
                out
            }
            ("whitelist", ["on" | "off"]) => {
                let enabled = args[0] == "on";
                let mut access = self.shared.access.write();
                access.whitelist.enabled = enabled;
                let text = if enabled {
                    "Whitelist is now turned on"
                } else {
                    "Whitelist is now turned off"
                };
                save_result(ok(text), access.save_whitelist())
            }
            ("whitelist", ["list"]) => {
                let access = self.shared.access.read();
                let names: Vec<&str> = access
                    .whitelist
                    .player
                    .iter()
                    .map(|w| w.name.as_str())
                    .collect();
                ok(format!(
                    "There are {} whitelisted player(s): {}",
                    names.len(),
                    names.join(", ")
                ))
            }
            ("whitelist", ["reload"]) | ("vanadite", ["reload"]) => self.reload_access(),
            ("whitelist", ["add", target]) => {
                let profiles = match self.profiles(sender, target) {
                    Ok(p) => p,
                    Err(e) => return err(e),
                };
                let mut access = self.shared.access.write();
                let mut out = Vec::new();
                for (id, name) in profiles {
                    out.push(if access.whitelist_add(id, &name) {
                        Text::plain(format!("Added {name} to the whitelist"))
                    } else {
                        Text::colored(format!("{name} is already whitelisted"), "red")
                    });
                }
                save_result(out, access.save_whitelist())
            }
            ("whitelist", ["remove", name]) => {
                let mut access = self.shared.access.write();
                if !access.whitelist_remove(name) {
                    return err(format!("{name} is not whitelisted"));
                }
                save_result(
                    ok(format!("Removed {name} from the whitelist")),
                    access.save_whitelist(),
                )
            }
            ("op" | "deop", [target]) => {
                let profiles = match self.profiles(sender, target) {
                    Ok(p) => p,
                    Err(e) => return err(e),
                };
                let mut out = Vec::new();
                {
                    let mut access = self.shared.access.write();
                    for (id, name) in &profiles {
                        let changed = if spec.name == "op" {
                            access.set_op(*id, name, MAX_LEVEL)
                        } else {
                            access.remove_op(*id)
                        };
                        out.push(match (spec.name, changed) {
                            ("op", true) => Text::plain(format!("Made {name} a server operator")),
                            ("op", false) => {
                                Text::colored(format!("{name} is already an operator"), "red")
                            }
                            (_, true) => {
                                Text::plain(format!("Made {name} no longer a server operator"))
                            }
                            (_, false) => {
                                Text::colored(format!("{name} is not an operator"), "red")
                            }
                        });
                    }
                    if let Err(e) = access.save_ops() {
                        out.push(Text::colored(
                            format!("Could not save operators: {e}"),
                            "red",
                        ));
                    }
                }
                for (id, _) in profiles {
                    self.refresh_permissions(id);
                }
                out
            }
            ("plugins", []) => {
                let list = self
                    .plugins
                    .as_ref()
                    .map(|h| h.summaries())
                    .unwrap_or_default();
                let mut out = ok(format!("Plugins ({}):", list.len()));
                for p in list {
                    let state = if p.enabled { "" } else { " (disabled)" };
                    out.push(Text::plain(format!(
                        "{} {} [{}.wasm]{state} - {}",
                        p.info.name, p.info.version, p.file, p.info.description
                    )));
                }
                out
            }
            ("vanadite", ["version"]) => ok(format!(
                "Vanadite {} for Minecraft {} (protocol {})",
                env!("CARGO_PKG_VERSION"),
                vanadite_data::GAME_VERSION,
                vanadite_data::PROTOCOL_VERSION
            )),
            ("vanadite", ["status"]) => self.status(),
            ("save-all", []) => {
                self.save_requested = true;
                ok("Saving the world in the background")
            }
            ("stop", []) => {
                self.stop = true;
                ok("Stopping the server")
            }
            _ => usage(),
        }
    }

    fn reload_access(&mut self) -> Out {
        let dir = self.base_dir.clone();
        match crate::access::Access::load(&dir) {
            Ok(fresh) => {
                *self.shared.access.write() = fresh;
                for i in 0..self.players.len() {
                    self.send_command_tree(i);
                }
                ok("Reloaded operators, permissions, bans and the whitelist")
            }
            Err(e) => err(format!("Reload failed, keeping the previous lists: {e}")),
        }
    }

    fn status(&self) -> Out {
        let r = &self.metrics.last_regions;
        vec![
            Text::plain(format!(
                "TPS {:.2}, MSPT {:.2}",
                self.metrics.tps(),
                self.metrics.mspt()
            )),
            Text::plain(format!(
                "Regions: {} with {} players; slowest {:.2} ms, sum {:.2} ms",
                r.regions,
                r.players,
                r.slowest.as_secs_f64() * 1000.0,
                r.total.as_secs_f64() * 1000.0
            )),
            Text::plain(format!(
                "Threads: {} region workers, {} chunk workers",
                self.executor.threads(),
                self.chunk_pool.current_num_threads()
            )),
            Text::plain(format!(
                "Chunks: {} loaded, {} generating, {} failed",
                self.world.chunks().len(),
                self.in_flight.len(),
                self.failed.len()
            )),
        ]
    }

    /// `/tp` in all its forms, like the reference server.
    fn teleport(&mut self, sender: Sender, args: &[&str]) -> Out {
        let me = || -> Result<Vec<usize>, String> {
            match sender.player() {
                Some(id) => Ok(vec![self.index_of(id).ok_or("You are not in the world")?]),
                None => Err("A player is required to run this command here".into()),
            }
        };
        // (targets, destination position, destination rotation or keep)
        let plan: Result<TeleportPlan, String> = match args {
            [dest] => me().and_then(|t| {
                let d = self.select_one(sender, dest)?;
                Ok((t, self.players[d].pos, Some(self.players[d].rot)))
            }),
            [x, y, z] => me().and_then(|t| Ok((t, position(&[x, y, z], self.sender_pos(sender))?, None))),
            [targets, dest] => self.select(sender, targets).and_then(|t| {
                let d = self.select_one(sender, dest)?;
                Ok((t, self.players[d].pos, Some(self.players[d].rot)))
            }),
            [targets, x, y, z] if looks_like_coordinate(x) => self
                .select(sender, targets)
                .and_then(|t| Ok((t, position(&[x, y, z], self.sender_pos(sender))?, None))),
            _ => Err("Usage: /tp <location> | <destination> | <targets> <location> | <targets> <destination>".into()),
        };
        let (targets, pos, rot) = match plan {
            Ok(p) => p,
            Err(e) => return err(e),
        };
        let mut out = Vec::new();
        for i in targets {
            let player = &mut self.players[i];
            let r = rot.unwrap_or(player.rot);
            player.teleport(pos, r);
            out.push(Text::plain(format!(
                "Teleported {} to {:.2}, {:.2}, {:.2}",
                player.profile.name, pos.0, pos.1, pos.2
            )));
        }
        out
    }

    /// Changes a player's game mode; returns the feedback line.
    pub(super) fn change_game_mode(&mut self, i: usize, mode: GameMode) -> String {
        let player = &mut self.players[i];
        player.set_game_mode(mode);
        let name = player.profile.name.clone();
        let entry = Self::info_entry(player);
        self.broadcast(&p::PlayerInfoUpdate {
            actions: p::info_action::UPDATE_GAME_MODE,
            entries: vec![entry],
        });
        format!("Set {name}'s game mode to {}", mode.name())
    }

    /// Sends the time of day to everyone.
    pub(super) fn broadcast_time(&mut self) {
        let packet = self.time_packet();
        self.broadcast(&packet);
    }

    pub(super) fn time_packet(&self) -> p::SetTime {
        p::SetTime {
            game_time: self.level.game_time,
            clocks: self
                .clock
                .map(|clock| p::ClockState {
                    clock,
                    total_ticks: self.level.day_time,
                    partial_tick: 0.0,
                    rate: if self.level.daylight_cycle { 1.0 } else { 0.0 },
                })
                .into_iter()
                .collect(),
        }
    }

    /// Remembers names of players that joined, for commands on offline players.
    pub(super) fn remember_player(&mut self, id: Uuid, name: &str) {
        self.known_players
            .insert(name.to_ascii_lowercase(), (id, name.to_string()));
    }
}

impl Sender {
    fn player(self) -> Option<i32> {
        match self {
            Sender::Player(id) => Some(id),
            Sender::Console => None,
        }
    }
}

fn reason_suffix(reason: &str) -> String {
    if reason.is_empty() {
        String::new()
    } else {
        format!(": {reason}")
    }
}

fn reason_line(reason: &str) -> String {
    if reason.is_empty() {
        String::new()
    } else {
        format!("\nReason: {reason}")
    }
}

fn save_result(mut out: Out, result: Result<(), crate::access::AccessError>) -> Out {
    if let Err(e) = result {
        out.push(Text::colored(format!("Could not save: {e}"), "red"));
    }
    out
}

/// Known players loaded from saved player data, keyed by lower-case name.
pub(super) fn known_players(saved: Vec<(String, String)>) -> HashMap<String, (Uuid, String)> {
    saved
        .into_iter()
        .filter_map(|(uuid, name)| Some((name.to_ascii_lowercase(), (Uuid::parse(&uuid)?, name))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_follow_the_reference_rules() {
        let base = (10.0, 64.0, -5.0);
        assert_eq!(
            position(&["~", "~1", "~-2.5"], base),
            Ok((10.0, 65.0, -7.5))
        );
        assert_eq!(
            position(&["100", "70", "-3"], base),
            Ok((100.5, 70.0, -2.5))
        );
        assert_eq!(
            position(&["100.25", "70.5", "3.0"], base),
            Ok((100.25, 70.5, 3.0))
        );
        assert!(position(&["^", "^", "^1"], base).is_err());
        assert!(position(&["x", "1", "2"], base).is_err());
        assert!(position(&["1", "2"], base).is_err());
    }

    #[test]
    fn time_units_and_items() {
        assert_eq!(ticks("100"), Ok(100));
        assert_eq!(ticks("5s"), Ok(100));
        assert_eq!(ticks("0.5d"), Ok(12000));
        assert!(ticks("-1").is_err());
        assert_eq!(item("stone").map(|i| i.1), Ok("minecraft:stone".into()));
        assert!(item("minecraft:air").is_err());
        assert!(item("nope").is_err());
        assert!(item("stone[custom_name='x']").is_err());
    }

    #[test]
    fn every_command_builds_a_tree_and_names_are_unique() {
        let mut names = std::collections::HashSet::new();
        for s in specs() {
            assert!(names.insert(s.name), "{}", s.name);
            for a in s.aliases {
                assert!(names.insert(a), "{a}");
            }
            assert_eq!((s.tree)(s.name).name(), s.name);
        }
        assert!(find_spec("TP").is_some_and(|s| s.name == "teleport"));
    }
}
