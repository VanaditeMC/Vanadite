//! Survival gameplay end to end: mining times, drops and picking items up.

use std::time::Duration;

use vanadite_packets::play as p;
use vanadite_protocol::{Position, VarInt};
use vanadite_server::config::{Config, GameMode, GeneratorKind};
use vanadite_testclient::TestClient;

const MIN_Y: i32 = -64;

fn survival_config() -> Config {
    let mut c = Config::default();
    c.server.bind = "127.0.0.1:0".parse().expect("addr");
    c.server.online_mode = false;
    c.server.view_distance = 4;
    c.server.simulation_distance = 4;
    c.server.default_game_mode = GameMode::Survival;
    c.world.generator = GeneratorKind::Flat;
    c.world.seed = "1".into();
    c.threads.region_workers = 2;
    c.threads.chunk_workers = 2;
    c.threads.network_workers = 2;
    c
}

fn item_id(name: &str) -> i32 {
    vanadite_data::static_registry_id("minecraft:item", name).expect("item") as i32
}

async fn dig(c: &mut TestClient, status: i32, pos: Position, sequence: i32) -> anyhow::Result<()> {
    c.send(&p::PlayerAction {
        status: VarInt(status),
        pos,
        face: 1,
        sequence: VarInt(sequence),
    })
    .await
}

#[test]
fn mining_takes_time_and_drops_items_that_can_be_picked_up() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let server = vanadite_server::start(survival_config(), dir.path())?;
    let addr = server.local_addr().to_string();
    let result = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(60), async {
            let mut alice = TestClient::join(&addr, "Alice").await?;
            alice.wait_for_spawn(2).await?;
            // Stand on the ground so mining is not slowed down.
            let (x, y, z) = alice.position;
            alice.move_to(x, y, z).await?;

            // Grass by hand takes 0.6 / 1 * 30 = 18 ticks; finishing at once is refused.
            let grass = Position::new(1, MIN_Y + 3, 0);
            dig(&mut alice, p::action::START_DESTROY_BLOCK, grass, 1).await?;
            dig(&mut alice, p::action::STOP_DESTROY_BLOCK, grass, 2).await?;
            tokio::time::sleep(Duration::from_millis(300)).await;
            alice.process_until(|c, _| c.acked_sequence >= 2).await?;
            assert_ne!(
                alice.block_state(1, MIN_Y + 3, 0, MIN_Y)?,
                0,
                "broken too early"
            );

            // Done properly it breaks and drops dirt next to the player, who picks it up.
            dig(&mut alice, p::action::START_DESTROY_BLOCK, grass, 3).await?;
            tokio::time::sleep(Duration::from_millis(1000)).await;
            dig(&mut alice, p::action::STOP_DESTROY_BLOCK, grass, 4).await?;
            alice
                .process_until(|c, _| {
                    c.block_updates
                        .iter()
                        .any(|(pos, s)| *pos == grass && *s == 0)
                })
                .await?;
            // The item fell into the hole; step down to it.
            alice.move_to(1.5, f64::from(MIN_Y + 3), 0.5).await?;
            let dirt = item_id("minecraft:dirt");
            alice
                .process_until(|c, _| {
                    c.inventory
                        .values()
                        .any(|&(item, n)| item == dirt && n == 1)
                })
                .await?;

            // Thrown items land and can be picked up again later.
            alice.send(&p::SetCarriedItem { slot: 0 }).await?;
            dig(&mut alice, p::action::DROP_ITEM, Position::new(0, 0, 0), 0).await?;
            alice.process_until(|c, _| c.inventory.is_empty()).await?;
            alice.process_until(|c, _| !c.entities.is_empty()).await?;
            // The thrower can pick it up after two seconds; walk to where it landed.
            let deadline = tokio::time::Instant::now() + Duration::from_millis(2500);
            alice
                .process_until(|_, _| tokio::time::Instant::now() >= deadline)
                .await?;
            let (ix, iy, iz) = *alice.entities.values().next().expect("item entity");
            alice.move_to(ix, iy.floor(), iz).await?;
            alice
                .process_until(|c, _| c.inventory.values().any(|&(item, _)| item == dirt))
                .await?;
            anyhow::Ok(())
        })
        .await?
    });
    server.stop();
    server.wait()?;
    result
}
