//! Loads the fixture plugin (`tests/fixture`, built for `wasm32-wasip2`) into a real host.
//! Requires the target: `rustup target add wasm32-wasip2`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use vanadite_plugins::{
    Action, BlockPos, GameMode, Grant, HostConfig, Player, PluginHost, ServerView, Snapshot, Vec3,
};

fn fixture() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let target = root.join("../../target/plugin-fixture");
            let status = std::process::Command::new(env!("CARGO"))
                .args(["build", "--release", "--quiet", "--target", "wasm32-wasip2"])
                .arg("--manifest-path")
                .arg(root.join("tests/fixture/Cargo.toml"))
                .arg("--target-dir")
                .arg(&target)
                .status()
                .expect("run cargo");
            assert!(
                status.success(),
                "building the test plugin failed (is the wasm32-wasip2 target installed?)"
            );
            target.join("wasm32-wasip2/release/vanadite_test_plugin.wasm")
        })
        .clone()
}

struct View;

impl ServerView for View {
    fn has_permission(&self, _player: &str, _name: &str, _node: &str, level: u8) -> bool {
        level == 0
    }
    fn block(&self, _pos: BlockPos) -> Option<String> {
        Some("minecraft:stone".into())
    }
    fn valid_block_state(&self, state: &str) -> bool {
        state.starts_with("minecraft:")
    }
}

fn player(name: &str) -> Player {
    Player {
        id: format!("00000000-0000-0000-0000-00000000000{}", name.len()),
        name: name.into(),
        position: Vec3 {
            x: 1.0,
            y: 64.0,
            z: 2.0,
        },
        yaw: 0.0,
        pitch: 0.0,
        game_mode: GameMode::Creative,
    }
}

fn host(dir: &std::path::Path, grants: HashMap<String, Grant>) -> PluginHost {
    std::fs::copy(fixture(), dir.join("test.wasm")).expect("copy plugin");
    let mut host = PluginHost::new(
        HostConfig {
            directory: dir.to_path_buf(),
            memory_limit_bytes: 32 << 20,
            call_timeout: Duration::from_millis(100),
            grants,
        },
        Arc::new(View),
    )
    .expect("host");
    host.set_snapshot(Snapshot {
        players: vec![player("Alice")],
        game_time: 10,
        day_time: 1000,
    });
    host.load_all().expect("load");
    host
}

#[test]
fn events_commands_and_tasks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut h = host(dir.path(), HashMap::new());
    let summary = h.summaries();
    assert_eq!(summary.len(), 1);
    assert!(summary[0].enabled);
    assert_eq!(summary[0].info.name, "Test");
    let names: Vec<String> = h.commands().into_iter().map(|c| c.spec.name).collect();
    assert_eq!(names, ["hello", "spin", "hog", "files", "admin"]);

    let alice = player("Alice");
    let join = h.player_join(&alice);
    assert!(
        matches!(&join[..], [Action::SendMessage { message, .. }] if message == "Welcome, Alice!")
    );

    assert!(h.chat(&alice, "hello there").0);
    assert!(!h.chat(&alice, "something forbidden").0);
    let pos = |y| BlockPos { x: 0, y, z: 0 };
    assert!(h.block_break(&alice, pos(64), "minecraft:stone").0);
    assert!(!h.block_break(&alice, pos(150), "minecraft:stone").0);
    assert!(!h.block_place(&alice, pos(64), "minecraft:tnt").0);

    let (lines, actions) = h
        .command(Some(&alice), "hi", &["Alice".into()])
        .expect("command");
    assert_eq!(lines, ["Hello Alice, 1 online, args [\"Alice\"]"]);
    assert!(matches!(&actions[..], [Action::Teleport { position, .. }] if position.y == 100.0));
    assert!(h.command(None, "nope", &[]).is_none());

    // The task scheduled at game time 10 with delay 2 runs once at 12.
    assert!(h.run_tasks(11).is_empty());
    assert!(matches!(&h.run_tasks(12)[..], [Action::Broadcast(m)] if m.starts_with("task ")));
    assert!(h.run_tasks(13).is_empty());

    h.disable_all();
    assert!(h.is_empty());
}

#[test]
fn runaway_plugins_are_stopped_and_disabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut h = host(dir.path(), HashMap::new());
    let start = Instant::now();
    let (lines, _) = h.command(None, "spin", &[]).expect("command");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    assert!(lines[0].contains("internal error"));
    assert!(h.is_empty(), "plugin is disabled after the timeout");

    let mut h = host(tempfile::tempdir().expect("tempdir").path(), HashMap::new());
    let (lines, _) = h.command(None, "hog", &[]).expect("command");
    assert!(lines[0].contains("internal error"));
    assert!(
        h.is_empty(),
        "plugin is disabled after running out of memory"
    );
}

#[test]
fn files_only_with_a_grant() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut h = host(dir.path(), HashMap::new());
    let (lines, _) = h.command(None, "files", &[]).expect("command");
    assert_eq!(lines, ["data:false root-entries:0"]);

    let dir = tempfile::tempdir().expect("tempdir");
    let grants = HashMap::from([(
        "test".to_string(),
        Grant {
            filesystem: true,
            network: false,
        },
    )]);
    let mut h = host(dir.path(), grants);
    let (lines, _) = h.command(None, "files", &[]).expect("command");
    assert!(lines[0].starts_with("data:true"), "{lines:?}");
    assert_eq!(
        std::fs::read(dir.path().join("test/test.txt")).expect("file"),
        b"ok"
    );
}
