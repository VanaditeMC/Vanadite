//! Runs the plugin host's test plugin inside a real server.
//! Requires the target: `rustup target add wasm32-wasip2`.

use std::path::PathBuf;

use vanadite_server::config::{Config, GeneratorKind};
use vanadite_testclient::TestClient;

fn build_test_plugin() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../vanadite-plugins");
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
        "building the test plugin failed (is wasm32-wasip2 installed?)"
    );
    target.join("wasm32-wasip2/release/vanadite_test_plugin.wasm")
}

#[test]
fn plugins_receive_events_and_run_commands() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_test_writer()
        .try_init();
    let dir = tempfile::tempdir()?;
    std::fs::create_dir_all(dir.path().join("plugins"))?;
    std::fs::copy(build_test_plugin(), dir.path().join("plugins/test.wasm"))?;
    let mut c = Config::default();
    c.server.bind = "127.0.0.1:0".parse()?;
    c.server.online_mode = false;
    c.server.view_distance = 4;
    c.world.generator = GeneratorKind::Flat;
    let server = vanadite_server::start(c, dir.path())?;
    let addr = server.local_addr().to_string();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            let mut alice = TestClient::join(&addr, "Alice").await?;
            alice.wait_for_spawn(1).await?;
            alice
                .process_until(|c, _| c.messages.iter().any(|m| m.contains("Welcome, Alice!")))
                .await?;

            // A plugin command with an alias; the tree includes it.
            alice.command("hi there").await?;
            alice
                .process_until(|c, _| {
                    c.messages
                        .iter()
                        .any(|m| m.contains("Hello Alice, 1 online, args [\"there\"]"))
                })
                .await?;
            // Without the permission or level, the admin command is unknown.
            alice.command("admin").await?;
            alice
                .process_until(|c, _| {
                    c.messages
                        .iter()
                        .any(|m| m.contains("Unknown or restricted"))
                })
                .await?;

            // A cancelled chat message is not broadcast; the next one is.
            alice.chat("this is forbidden").await?;
            alice.chat("this is fine").await?;
            alice
                .process_until(|c, _| {
                    c.messages
                        .iter()
                        .any(|m| m.contains("<Alice> this is fine"))
                })
                .await?;
            assert!(!alice.messages.iter().any(|m| m.contains("forbidden")));

            // The scheduled task broadcast.
            alice
                .process_until(|c, _| c.messages.iter().any(|m| m.contains("task ")))
                .await?;
            anyhow::Ok(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("timed out"))?
    })?;
    server.commands().send("plugins");
    server.stop();
    server.wait()?;
    Ok(())
}
