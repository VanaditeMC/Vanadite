//! A light source in chunk (-1, 0) illuminates chunk (0, 0) on both sides
//! of a join and is then removed from both clients without a chunk resend.

use std::time::Duration;

use vanadite_packets::{Packet, play as p};
use vanadite_protocol::{Position, VarInt};
use vanadite_server::config::{Config, GameMode, GeneratorKind};
use vanadite_testclient::TestClient;

async fn next_update(client: &mut TestClient) -> anyhow::Result<p::LightData> {
    loop {
        let packet = client.process().await?;
        if packet.id == p::LightUpdate::ID {
            let update = p::LightUpdate::from_body(&packet.body)?;
            if (update.x.0, update.z.0) == (0, 0) {
                return Ok(update.light);
            }
        }
    }
}

fn check_torch(light: &p::LightData) {
    // At (0, -60, 2), one block east of the torch. Layer 0 is below the world.
    assert!(light.block_mask.get(1));
    assert!(!light.empty_block_mask.get(1));
    let pair = light.block_light[0].0[(4 * 256 + 2 * 16) / 2];
    assert_eq!(pair & 15, 13);
    assert_eq!(pair >> 4, 12);
}

#[test]
fn players_receive_cross_chunk_light_on_place_join_and_break() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut config = Config::default();
    config.server.bind = "127.0.0.1:0".parse()?;
    config.server.online_mode = false;
    config.server.default_game_mode = GameMode::Survival;
    config.server.view_distance = 3;
    config.server.simulation_distance = 3;
    config.world.generator = GeneratorKind::Flat;
    config.threads.region_workers = 2;
    config.threads.chunk_workers = 2;
    config.threads.network_workers = 2;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let server = vanadite_server::start(config, dir.path())?;
    let addr = server.local_addr().to_string();
    let result = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut alice = TestClient::join(&addr, "Alice").await?;
            alice.wait_for_spawn(1).await?;
            assert!(server.commands().send("give Alice minecraft:torch 1"));
            let torch = vanadite_data::static_registry_id("minecraft:item", "minecraft:torch")
                .expect("torch") as i32;
            alice
                .process_until(|c, _| c.inventory.values().any(|&(i, _)| i == torch))
                .await?;
            alice
                .send(&p::UseItemOn {
                    hand: VarInt(0),
                    pos: Position::new(-1, -61, 2),
                    face: VarInt(1),
                    cursor_x: 0.5,
                    cursor_y: 1.0,
                    cursor_z: 0.5,
                    inside: false,
                    world_border_hit: false,
                    sequence: VarInt(1),
                })
                .await?;
            let update = next_update(&mut alice).await?;
            check_torch(&update);
            assert!(update.sky_light.is_empty());
            let mut bob = TestClient::join(&addr, "Bob").await?;
            loop {
                let packet = bob.process().await?;
                if packet.id == p::LevelChunkWithLight::ID {
                    let chunk = p::LevelChunkWithLight::from_body(&packet.body)?;
                    if (chunk.x, chunk.z) == (0, 0) {
                        check_torch(&chunk.light);
                        break;
                    }
                }
            }
            bob.wait_for_spawn(1).await?;
            alice
                .send(&p::PlayerAction {
                    status: VarInt(p::action::START_DESTROY_BLOCK),
                    pos: Position::new(-1, -60, 2),
                    face: 1,
                    sequence: VarInt(2),
                })
                .await?;
            for client in [&mut alice, &mut bob] {
                let clear = next_update(client).await?;
                assert!(clear.empty_block_mask.get(1));
                assert!(!clear.block_mask.get(1));
                assert!(clear.block_light.is_empty());
                assert!(clear.sky_light.is_empty());
            }
            anyhow::Ok(())
        })
        .await?
    });
    server.stop();
    server.wait()?;
    result
}
