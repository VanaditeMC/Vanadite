//! Plugin used by the host's tests. Each behaviour exercises one part of the API or a limit.

wit_bindgen::generate!({
    path: "../../../../wit/plugin.wit",
    world: "plugin",
});

use std::cell::Cell;

use vanadite::plugin::server::{self, *};
use vanadite::plugin::types::{CommandSpec, LogLevel};

struct TestPlugin;

thread_local! {
    static TICKS: Cell<u32> = const { Cell::new(0) };
}

impl Guest for TestPlugin {
    fn info() -> PluginInfo {
        PluginInfo {
            id: "test".into(),
            name: "Test".into(),
            version: "1.0.0".into(),
            authors: vec!["Vanadite".into()],
            description: "Exercises the plugin API".into(),
        }
    }

    fn enable() -> Result<(), String> {
        for (name, level) in [
            ("hello", 0),
            ("spin", 0),
            ("hog", 0),
            ("files", 0),
            ("admin", 4),
        ] {
            register_command(&CommandSpec {
                name: name.into(),
                aliases: if name == "hello" {
                    vec!["hi".into()]
                } else {
                    vec![]
                },
                description: format!("test command {name}"),
                usage: format!("/{name}"),
                permission: format!("test.{name}"),
                level,
            })?;
        }
        schedule(2, 0);
        log(LogLevel::Info, "enabled");
        Ok(())
    }

    fn disable() {
        log(LogLevel::Info, "disabled");
    }

    fn on_player_join(player: Player) {
        send_message(&player.id, &format!("Welcome, {}!", player.name));
    }

    fn on_player_quit(player: Player) {
        broadcast(&format!("{} left", player.name));
    }

    fn on_chat(_player: Player, message: String) -> bool {
        !message.contains("forbidden")
    }

    fn on_block_break(_player: Player, position: BlockPos, _block: String) -> bool {
        position.y < 100
    }

    fn on_block_place(_player: Player, _position: BlockPos, block: String) -> bool {
        block != "minecraft:tnt"
    }

    fn on_command(sender: Option<Player>, command: String, args: Vec<String>) -> Vec<String> {
        match command.as_str() {
            "hello" => {
                let who = sender.map_or("console".to_string(), |p| p.name);
                let online = players().len();
                if let Some(p) = args.first().and_then(|a| find_player(a)) {
                    server::teleport(
                        &p.id,
                        vanadite::plugin::types::Vec3 {
                            x: 0.5,
                            y: 100.0,
                            z: 0.5,
                        },
                    );
                }
                vec![format!("Hello {who}, {online} online, args {args:?}")]
            }
            "spin" => loop {
                std::hint::black_box(());
            },
            "hog" => {
                let mut v: Vec<Vec<u8>> = Vec::new();
                loop {
                    v.push(vec![1u8; 1 << 20]);
                    std::hint::black_box(&v);
                }
            }
            "files" => {
                let wrote = std::fs::write("/data/test.txt", b"ok").is_ok();
                let escaped = std::fs::read_dir("/").map(|d| d.count()).unwrap_or(0);
                vec![format!("data:{wrote} root-entries:{escaped}")]
            }
            _ => vec!["unknown".into()],
        }
    }

    fn on_task(task: u32) {
        TICKS.with(|t| t.set(t.get() + 1));
        broadcast(&format!("task {task} ran"));
    }
}

export!(TestPlugin);
