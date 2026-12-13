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
    c.server.default_game_mode = vanadite_server::config::GameMode::Creative;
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
fn normal_world_streams_mixed_biomes_at_block_resolution() -> anyhow::Result<()> {
    use vanadite_world::{ChunkPos, Geometry, OverworldGenerator, WorldGenerator};
    let mut config = test_config();
    config.world.generator = GeneratorKind::Normal;
    let seed = config.seed().expect("test seed");
    let generator = OverworldGenerator::new(
        seed,
        Geometry {
            min_y: MIN_Y,
            height: 384,
            sea_level: 63,
            biome: 0,
        },
    );
    let dir = tempfile::tempdir()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let server = vanadite_server::start(config, dir.path())?;
    let addr = server.local_addr().to_string();
    let result = rt.block_on(async {
        let mut c = TestClient::join(&addr, "Explorer").await?;
        c.wait_for_spawn(3).await?;
        for &(cx, cz) in &c.chunks {
            let x = cx * 16;
            let z = cz * 16;
            let first = c.biome(x, MIN_Y, z, MIN_Y)?;
            if [0, 4, 8, 12].into_iter().all(|dx| {
                [0, 4, 8, 12]
                    .into_iter()
                    .all(|dz| c.biome(x + dx, MIN_Y, z + dz, MIN_Y).ok() == Some(first))
            }) {
                continue;
            }
            let expected = generator.generate(ChunkPos::new(cx, cz));
            for y in [MIN_Y, 63, 64, 319] {
                for dx in 0..16 {
                    for dz in 0..16 {
                        assert_eq!(
                            Some(c.biome(x + dx, y, z + dz, MIN_Y)?),
                            expected.biome(x + dx, y, z + dz)
                        );
                    }
                }
                assert_eq!(c.block_state(x, y, z, MIN_Y)?, expected.block(x, y, z).0);
            }
            return Ok(());
        }
        anyhow::bail!("fixture must include a biome boundary");
    });
    server.stop();
    server.wait()?;
    result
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

#[test]
fn players_see_each_other_move_glide_and_leave() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let server = vanadite_server::start(test_config(), dir.path())?;
    let addr = server.local_addr().to_string();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let mut alice = TestClient::join(&addr, "Alice").await?;
        alice.wait_for_spawn(2).await?;
        let mut bob = TestClient::join(&addr, "Bob").await?;
        bob.wait_for_spawn(2).await?;
        let alice_id = alice.entity_id;
        bob.process_until(|c, _| c.entities.contains_key(&alice_id))
            .await?;
        let bob_id = bob.entity_id;
        alice
            .process_until(|c, _| c.entities.contains_key(&bob_id))
            .await?;

        // Movement is mirrored to the other player.
        alice.move_to(3.5, f64::from(MIN_Y + 4), 2.5).await?;
        bob.process_until(|c, _| {
            c.entities.get(&alice_id) == Some(&(3.5, f64::from(MIN_Y + 4), 2.5))
        })
        .await?;

        // Gliding needs an elytra in the chest slot and the player in the air.
        let elytra = vanadite_data::static_registry_id("minecraft:item", "minecraft:elytra")
            .expect("elytra") as i32;
        let mut item = Vec::new();
        vanadite_protocol::codec::write_var_int(&mut item, 1);
        vanadite_protocol::codec::write_var_int(&mut item, elytra);
        item.extend_from_slice(&[0, 0]);
        alice
            .send(&p::SetCreativeModeSlot {
                slot: 6,
                item: vanadite_protocol::types::RemainingBytes(item),
            })
            .await?;
        alice
            .send(&p::MovePlayerPos {
                x: 3.5,
                y: f64::from(MIN_Y + 10),
                z: 2.5,
                flags: 0,
            })
            .await?;
        alice
            .send(&p::PlayerCommand {
                entity_id: VarInt(alice_id),
                action: VarInt(p::player_command::START_FALL_FLYING),
                data: VarInt(0),
            })
            .await?;
        let gliding = |c: &TestClient| {
            c.entity_flags
                .get(&alice_id)
                .is_some_and(|f| f & p::data::flags::FALL_FLYING != 0)
        };
        bob.process_until(|c, _| gliding(c)).await?;
        alice.process_until(|c, _| gliding(c)).await?;

        // Landing ends the glide.
        alice
            .send(&p::MovePlayerPos {
                x: 3.5,
                y: f64::from(MIN_Y + 4),
                z: 2.5,
                flags: p::move_flags::ON_GROUND,
            })
            .await?;
        bob.process_until(|c, _| !gliding(c)).await?;

        // Leaving despawns the entity.
        drop(alice);
        bob.process_until(|c, _| !c.entities.contains_key(&alice_id))
            .await?;
        anyhow::Ok(())
    })?;
    server.stop();
    server.wait()?;
    Ok(())
}

#[test]
fn vanarelay_forwarding_accepts_the_proxy_and_rejects_others() -> anyhow::Result<()> {
    use vanadite_server::config::ProxyMode;
    use vanadite_server::forwarding::{VANARELAY_CHANNEL, proxy};

    const SECRET: &str = "test-secret-test-secret-test-secret";
    let dir = tempfile::tempdir()?;
    let mut config = test_config();
    config.server.online_mode = true; // ignored in proxy mode; the proxy authenticates
    config.proxy.mode = ProxyMode::Vanarelay;
    config.proxy.secret = SECRET.into();
    let server = vanadite_server::start(config, dir.path())?;
    let addr = server.local_addr().to_string();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let forwarded = vanadite_packets::GameProfile {
            id: vanadite_protocol::Uuid(0x069a79f444e94726a5befca90e38aaf5),
            name: "Forwarded".into(),
            properties: vec![vanadite_packets::ProfileProperty {
                name: "textures".into(),
                value: "e30=".into(),
                signature: Some("c2ln".into()),
            }],
        };
        let mut player = TestClient::join_with(&addr, "Forwarded", |channel, payload| {
            assert_eq!(channel, VANARELAY_CHANNEL);
            Some(proxy::answer(SECRET, payload, "203.0.113.9", &forwarded))
        })
        .await?;
        player.wait_for_spawn(1).await?;

        // A direct client (no answer) and a proxy with the wrong secret are refused.
        let direct = TestClient::join(&addr, "Direct").await;
        assert!(
            direct.as_ref().is_err_and(|e| e
                .to_string()
                .contains("only accepts connections through its proxy")),
            "direct connection must be refused: {direct:?}"
        );
        let wrong = TestClient::join_with(&addr, "Wrong", |_, payload| {
            Some(proxy::answer(
                "wrong-secret-wrong-secret-wrong-sec",
                payload,
                "203.0.113.9",
                &forwarded,
            ))
        })
        .await;
        assert!(
            wrong
                .as_ref()
                .is_err_and(|e| e.to_string().contains("Unable to verify")),
            "bad signature must be refused: {wrong:?}"
        );
        anyhow::Ok(())
    })?;
    server.stop();
    server.wait()?;
    Ok(())
}

#[test]
fn operators_commands_and_bans() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let server = vanadite_server::start(test_config(), dir.path())?;
    let addr = server.local_addr().to_string();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let mut alice = TestClient::join(&addr, "Alice").await?;
        alice.wait_for_spawn(1).await?;
        alice
            .process_until(|c, _| c.op_level == Some(0) && c.command_trees > 0)
            .await?;

        // Not an operator: restricted commands are refused.
        alice.command("tp 1 2 3").await?;
        alice
            .process_until(|c, _| c.messages.iter().any(|m| m.contains("restricted command")))
            .await?;

        // The console makes Alice an operator; she gets level 4 and a new tree.
        assert!(server.commands().send("op Alice"));
        alice.process_until(|c, _| c.op_level == Some(4)).await?;
        assert!(dir.path().join("ops.toml").exists());

        // /tp with block coordinates targets the block centre.
        let before = alice.teleports;
        alice.command("tp 100 70 -3").await?;
        alice
            .process_until(|c, _| c.teleports > before && c.position == (100.5, 70.0, -2.5))
            .await?;
        alice.command("tp Alice ~1 ~ ~").await?;
        alice
            .process_until(|c, _| c.position == (101.5, 70.0, -2.5))
            .await?;

        // /give fills stacks up to the item's maximum stack size.
        let diamond = vanadite_data::static_registry_id("minecraft:item", "minecraft:diamond")
            .expect("diamond") as i32;
        alice.command("give @s diamond 70").await?;
        alice
            .process_until(|c, _| {
                c.inventory.get(&0) == Some(&(diamond, 64))
                    && c.inventory.get(&1) == Some(&(diamond, 6))
            })
            .await?;

        // F3+F4 game mode switcher.
        alice.send(&p::ChangeGameMode { mode: VarInt(3) }).await?;
        alice.process_until(|c, _| c.game_mode == Some(3)).await?;

        // Bans kick and keep the player out.
        let mut bob = TestClient::join(&addr, "Bob").await?;
        bob.wait_for_spawn(1).await?;
        assert!(server.commands().send("ban Bob griefing"));
        assert!(
            bob.process_until(|_, _| false).await.is_err(),
            "Bob is kicked"
        );
        let again = TestClient::join(&addr, "Bob").await;
        assert!(
            again
                .as_ref()
                .is_err_and(|e| e.to_string().contains("griefing")),
            "banned player cannot rejoin: {again:?}"
        );
        assert!(server.commands().send("pardon Bob"));
        tokio::time::sleep(Duration::from_millis(200)).await;
        TestClient::join(&addr, "Bob").await?;
        anyhow::Ok(())
    })?;
    server.stop();
    server.wait()?;
    Ok(())
}
