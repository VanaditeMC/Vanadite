//! End-to-end tests: a real server instance and simulated clients over TCP.

use std::time::Duration;

use vanadite_packets::play as p;
use vanadite_protocol::{Position, VarInt};
use vanadite_server::config::{Config, GeneratorKind};
use vanadite_testclient::TestClient;

const MIN_Y: i32 = -64;

fn test_config() -> Config {
    let mut c = Config::default();
    c.server.bind = "127.0.0.1:0".parse().expect("addr");
    c.server.online_mode = false;
    c.server.view_distance = 4;
    c.server.simulation_distance = 4;
    c.world.generator = GeneratorKind::Flat;
    c.world.seed = "1".into();
    c.threads.region_workers = 2;
    c.threads.chunk_workers = 2;
    c.threads.network_workers = 2;
    c
}

fn block_id(name: &str) -> u32 {
    vanadite_data::default_state(name).0
}

#[test]
fn join_build_chat_and_persist() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let client_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    // ---- first run
    let server = vanadite_server::start(test_config(), dir.path())?;
    let addr = server.local_addr().to_string();
    client_rt.block_on(async {
        let status = TestClient::status(&addr).await?;
        assert_eq!(
            status["version"]["protocol"],
            vanadite_data::PROTOCOL_VERSION
        );
        assert_eq!(status["players"]["online"], 0);

        let mut alice = TestClient::join(&addr, "Alice").await?;
        alice.wait_for_spawn(2).await?;
        // Flat world: bedrock, dirt, dirt, grass; spawn on top of the grass.
        assert_eq!(alice.position.1, f64::from(MIN_Y + 4));
        assert_eq!(
            alice.block_state(0, MIN_Y + 3, 0, MIN_Y)?,
            block_id("minecraft:grass_block")
        );
        assert_eq!(
            alice.block_state(0, MIN_Y, 0, MIN_Y)?,
            block_id("minecraft:bedrock")
        );

        // Break a block in creative mode.
        alice
            .send(&p::PlayerAction {
                status: VarInt(p::action::START_DESTROY_BLOCK),
                pos: Position::new(0, MIN_Y + 3, 1),
                face: 1,
                sequence: VarInt(1),
            })
            .await?;
        alice
            .process_until(|c, _| {
                c.block_updates
                    .iter()
                    .any(|(pos, s)| *pos == Position::new(0, MIN_Y + 3, 1) && *s == 0)
            })
            .await?;

        // Place stone from the creative hotbar on top of the grass.
        let stone_item = vanadite_data::static_registry_id("minecraft:item", "minecraft:stone")
            .expect("stone") as i32;
        let mut item = Vec::new();
        vanadite_protocol::codec::write_var_int(&mut item, 1);
        vanadite_protocol::codec::write_var_int(&mut item, stone_item);
        item.extend_from_slice(&[0, 0]);
        alice
            .send(&p::SetCreativeModeSlot {
                slot: 36,
                item: vanadite_protocol::types::RemainingBytes(item),
            })
            .await?;
        alice
            .send(&p::UseItemOn {
                hand: VarInt(0),
                pos: Position::new(2, MIN_Y + 3, 0),
                face: VarInt(1),
                cursor_x: 0.5,
                cursor_y: 1.0,
                cursor_z: 0.5,
                inside: false,
                world_border_hit: false,
                sequence: VarInt(2),
            })
            .await?;
        let stone = block_id("minecraft:stone") as i32;
        alice
            .process_until(|c, _| {
                c.block_updates
                    .iter()
                    .any(|(pos, s)| *pos == Position::new(2, MIN_Y + 4, 0) && *s == stone)
            })
            .await?;

        // A second player sees the first one's changes and chat.
        let mut bob = TestClient::join(&addr, "Bob").await?;
        bob.wait_for_spawn(2).await?;
        assert_eq!(
            bob.block_state(0, MIN_Y + 3, 1, MIN_Y)?,
            0,
            "broken block is air for others"
        );
        assert_eq!(
            bob.block_state(2, MIN_Y + 4, 0, MIN_Y)? as i32,
            stone,
            "placed block is visible to others"
        );
        bob.chat("hello from bob").await?;
        alice
            .process_until(|c, _| c.messages.iter().any(|m| m.contains("hello from bob")))
            .await?;

        // Move Alice; the position must survive a restart.
        alice.move_to(5.5, f64::from(MIN_Y + 4), 5.5).await?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        anyhow::Ok(())
    })?;
    server.stop();
    server.wait()?;

    // ---- second run on the same directory
    let server = vanadite_server::start(test_config(), dir.path())?;
    let addr = server.local_addr().to_string();
    client_rt.block_on(async {
        let mut alice = TestClient::join(&addr, "Alice").await?;
        alice.wait_for_spawn(1).await?;
        assert_eq!(
            alice.position,
            (5.5, f64::from(MIN_Y + 4), 5.5),
            "player position persisted"
        );
        alice
            .process_until(|c, _| c.chunks.contains(&(0, 0)))
            .await?;
        assert_eq!(
            alice.block_state(0, MIN_Y + 3, 1, MIN_Y)?,
            0,
            "broken block persisted"
        );
        assert_eq!(
            alice.block_state(2, MIN_Y + 4, 0, MIN_Y)?,
            block_id("minecraft:stone"),
            "placed block persisted"
        );
        anyhow::Ok(())
    })?;
    server.stop();
    server.wait()?;
    Ok(())
}

#[test]
fn wrong_protocol_version_is_rejected_with_a_message() -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use vanadite_packets::Packet;
    use vanadite_packets::handshake::{Intention, intent};

    let dir = tempfile::tempdir()?;
    let server = vanadite_server::start(test_config(), dir.path())?;
    let addr = server.local_addr();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let response = rt.block_on(async {
        let mut s = tokio::net::TcpStream::connect(addr).await?;
        let mut out = Vec::new();
        let hs = Intention {
            protocol_version: VarInt(vanadite_data::PROTOCOL_VERSION - 1),
            host: "localhost".into(),
            port: addr.port(),
            intent: VarInt(intent::LOGIN),
        };
        vanadite_protocol::frame::write_frame(&mut out, &hs.to_payload(), None);
        let hello = vanadite_packets::login::Hello {
            name: "Old".into(),
            profile_id: vanadite_protocol::Uuid::NIL,
        };
        vanadite_protocol::frame::write_frame(&mut out, &hello.to_payload(), None);
        s.write_all(&out).await?;
        let mut buf = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut buf)).await??;
        anyhow::Ok(buf)
    })?;
    let text = String::from_utf8_lossy(&response);
    assert!(
        text.contains(vanadite_data::GAME_VERSION),
        "disconnect names the supported version: {text}"
    );
    server.stop();
    server.wait()?;
    Ok(())
}
