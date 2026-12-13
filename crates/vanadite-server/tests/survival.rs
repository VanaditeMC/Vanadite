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

            // Grass by hand takes 0.6 / 1 * 30 = 18 ticks. Finishing at once does not break it
            // now; like vanilla the server completes the dig when its own time is up.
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
            assert!(
                !alice.block_updates.iter().any(|(pos, _)| *pos == grass),
                "an early finish must not reset the block on the client"
            );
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

/// Use the 26.4 wire ordinals directly. Sharing the server constants here would
/// conceal a shifted STOP_DESTROY_BLOCK being mistaken for DROP_ALL_ITEMS.
#[test]
fn protocol_778_finishing_grass_keeps_the_held_flowers() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let server = vanadite_server::start(survival_config(), dir.path())?;
    let addr = server.local_addr().to_string();
    let result = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut c = TestClient::join(&addr, "Gardener").await?;
            c.wait_for_spawn(1).await?;
            let (x, y, z) = c.position;
            c.move_to(x, y, z).await?;
            let grass = Position::new(1, MIN_Y + 3, 0);
            let flowers = item_id("minecraft:dandelion");
            let dirt = item_id("minecraft:dirt");
            assert!(server.commands().send("give Gardener dandelion 3"));
            c.process_until(|c, _| c.inventory.get(&0) == Some(&(flowers, 3)))
                .await?;
            let teleports = c.teleports;
            dig(&mut c, 0, grass, 1).await?;
            c.process_until(|c, _| c.acked_sequence >= 1).await?;
            tokio::time::sleep(Duration::from_millis(1000)).await;
            dig(&mut c, 1, grass, 2).await?; // change destroy direction
            dig(&mut c, 3, grass, 3).await?; // finish
            c.process_until(|c, _| {
                c.acked_sequence >= 3 || c.inventory.get(&0) != Some(&(flowers, 3))
            })
            .await?;
            assert_eq!(
                c.inventory.get(&0),
                Some(&(flowers, 3)),
                "finishing mining discarded the held stack"
            );
            if !c.block_updates.contains(&(grass, 0)) {
                c.process_until(|c, _| c.block_updates.contains(&(grass, 0)))
                    .await?;
            }
            c.move_to(1.5, f64::from(MIN_Y + 3), 0.5).await?;
            c.process_until(|c, _| c.inventory.values().any(|s| *s == (dirt, 1)))
                .await?;
            assert_eq!(c.inventory.get(&0), Some(&(flowers, 3)));
            assert_eq!(c.teleports, teleports);
            let origin = Position::new(0, 0, 0);
            dig(&mut c, 5, origin, 0).await?; // discard one
            c.process_until(|c, _| c.inventory.get(&0) == Some(&(flowers, 2)))
                .await?;
            dig(&mut c, 4, origin, 0).await?; // discard the rest
            c.process_until(|c, _| !c.inventory.contains_key(&0))
                .await?;
            anyhow::Ok(())
        })
        .await?
    });
    server.stop();
    server.wait()?;
    result
}

#[test]
fn inventory_crafting_and_crafting_tables() -> anyhow::Result<()> {
    use p::click;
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
            let log = item_id("minecraft:oak_log");
            let planks = item_id("minecraft:oak_planks");
            assert!(server.commands().send("give Alice minecraft:oak_log 3"));
            alice
                .process_until(|c, _| c.inventory.values().any(|&(i, n)| i == log && n == 3))
                .await?;

            // Pick up the logs (hotbar slot 0 is window slot 36) and put one into the grid.
            alice.click(0, 36, 0, click::PICKUP).await?;
            assert_eq!(alice.window.as_ref().map(|w| w.2), Some((log, 3)));
            alice.click(0, 1, 1, click::PICKUP).await?;
            assert_eq!(alice.slot(1), (log, 1));
            assert_eq!(alice.slot(0), (planks, 4), "crafting result shown");
            // Put the rest back, then shift-click the result into the inventory.
            alice.click(0, 36, 0, click::PICKUP).await?;
            alice.click(0, 0, 0, click::QUICK_MOVE).await?;
            assert_eq!(alice.slot(1), (0, 0), "log used up");
            assert_eq!(alice.slot(0), (0, 0));
            let planks_total: i32 = (9..45)
                .filter(|&s| alice.slot(s).0 == planks)
                .map(|s| alice.slot(s).1)
                .sum();
            assert_eq!(planks_total, 4);

            // Four planks make a crafting table; place it and open it.
            let planks_slot = (9..45)
                .find(|&s| alice.slot(s).0 == planks)
                .expect("planks") as i16;
            alice.click(0, planks_slot, 0, click::PICKUP).await?;
            for grid in 1..=4 {
                alice.click(0, grid, 1, click::PICKUP).await?;
            }
            let table = item_id("minecraft:crafting_table");
            assert_eq!(alice.slot(0), (table, 1));
            alice.click(0, 0, 0, click::PICKUP).await?;
            alice.click(0, 37, 0, click::PICKUP).await?;
            assert_eq!(alice.slot(37), (table, 1));
            alice.send(&p::SetCarriedItem { slot: 1 }).await?;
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
                    sequence: VarInt(1),
                })
                .await?;
            let table_state = vanadite_data::default_state("minecraft:crafting_table").0 as i32;
            alice
                .process_until(|c, _| {
                    c.block_updates
                        .iter()
                        .any(|(pos, s)| *pos == Position::new(2, MIN_Y + 4, 0) && *s == table_state)
                })
                .await?;
            alice
                .send(&p::UseItemOn {
                    hand: VarInt(0),
                    pos: Position::new(2, MIN_Y + 4, 0),
                    face: VarInt(1),
                    cursor_x: 0.5,
                    cursor_y: 1.0,
                    cursor_z: 0.5,
                    inside: false,
                    world_border_hit: false,
                    sequence: VarInt(2),
                })
                .await?;
            alice.process_until(|c, _| !c.opened.is_empty()).await?;
            let crafting = vanadite_data::static_registry_id("minecraft:menu", "minecraft:crafting")
                .expect("menu") as i32;
            assert_eq!(alice.opened[0].1, crafting);
            anyhow::Ok(())
        })
        .await?
    });
    server.stop();
    server.wait()?;
    result
}

async fn use_on(c: &mut TestClient, pos: Position, sequence: i32) -> anyhow::Result<()> {
    c.send(&p::UseItemOn {
        hand: VarInt(0),
        pos,
        face: VarInt(1),
        cursor_x: 0.5,
        cursor_y: 1.0,
        cursor_z: 0.5,
        inside: false,
        world_border_hit: false,
        sequence: VarInt(sequence),
    })
    .await
}

#[test]
fn chests_keep_items_across_restarts_and_furnaces_smelt() -> anyhow::Result<()> {
    use p::click;
    let dir = tempfile::tempdir()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let chest_pos = Position::new(2, MIN_Y + 4, 0);
    let furnace_pos = Position::new(-2, MIN_Y + 4, 0);
    let ingot = item_id("minecraft:iron_ingot");
    let diamond = item_id("minecraft:diamond");

    let server = vanadite_server::start(survival_config(), dir.path())?;
    let addr = server.local_addr().to_string();
    let first = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(60), async {
            let mut alice = TestClient::join(&addr, "Alice").await?;
            alice.wait_for_spawn(2).await?;
            for give in [
                "give Alice minecraft:chest 1",
                "give Alice minecraft:furnace 1",
                "give Alice minecraft:diamond 5",
                "give Alice minecraft:raw_iron 2",
                "give Alice minecraft:coal 1",
            ] {
                assert!(server.commands().send(give));
            }
            alice.process_until(|c, _| c.inventory.len() == 5).await?;

            // Place and fill the chest (hotbar slot 0 holds it).
            alice.send(&p::SetCarriedItem { slot: 0 }).await?;
            use_on(&mut alice, Position::new(2, MIN_Y + 3, 0), 1).await?;
            alice.process_until(|c, _| c.acked_sequence >= 1).await?;
            use_on(&mut alice, chest_pos, 2).await?;
            alice.process_until(|c, _| !c.opened.is_empty()).await?;
            let id = alice.opened[0].0;
            alice
                .process_until(|c, _| c.window.as_ref().is_some_and(|w| w.0 == id))
                .await?;
            // Chest slots 0..27, then the inventory; the diamonds are in hotbar slot 2.
            alice.click(id, 27 + 27 + 2, 0, click::QUICK_MOVE).await?;
            assert_eq!(alice.slot(0), (diamond, 5));

            // Furnace: raw iron (hotbar 3) and coal (hotbar 4) by shift-click.
            alice.send(&p::SetCarriedItem { slot: 1 }).await?;
            use_on(&mut alice, Position::new(-2, MIN_Y + 3, 0), 3).await?;
            alice.process_until(|c, _| c.acked_sequence >= 3).await?;
            use_on(&mut alice, furnace_pos, 4).await?;
            alice.process_until(|c, _| c.opened.len() == 2).await?;
            let id = alice.opened[1].0;
            alice
                .process_until(|c, _| c.window.as_ref().is_some_and(|w| w.0 == id))
                .await?;
            alice.click(id, 3 + 27 + 3, 0, click::QUICK_MOVE).await?;
            alice.click(id, 3 + 27 + 4, 0, click::QUICK_MOVE).await?;
            assert_eq!(alice.slot(0).1, 2, "raw iron in the input");
            assert_eq!(alice.slot(1).1, 1, "coal in the fuel slot");
            // 200 ticks per item.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
            while alice.slot(2) != (ingot, 2) && tokio::time::Instant::now() < deadline {
                alice.window = None;
                alice.process_until(|c, _| c.window.is_some()).await?;
            }
            assert_eq!(alice.slot(2), (ingot, 2), "both smelted");
            anyhow::Ok(())
        })
        .await?
    });
    server.stop();
    server.wait()?;
    first?;

    let server = vanadite_server::start(survival_config(), dir.path())?;
    let addr = server.local_addr().to_string();
    let second = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut alice = TestClient::join(&addr, "Alice").await?;
            alice.wait_for_spawn(2).await?;
            use_on(&mut alice, chest_pos, 1).await?;
            alice.process_until(|c, _| !c.opened.is_empty()).await?;
            let id = alice.opened[0].0;
            alice
                .process_until(|c, _| c.window.as_ref().is_some_and(|w| w.0 == id))
                .await?;
            assert_eq!(alice.slot(0), (diamond, 5), "chest contents persisted");
            anyhow::Ok(())
        })
        .await?
    });
    server.stop();
    server.wait()?;
    second
}

/// A dig started mid-jump and finished on the ground must use the progress at the finish,
/// like vanilla. Before, the airborne start made the server reject it and put the block back,
/// which pushed the real client out of the hole.
#[test]
fn dig_started_in_the_air_breaks_without_resetting_the_block() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let server = vanadite_server::start(survival_config(), dir.path())?;
    let addr = server.local_addr().to_string();
    let result = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut alice = TestClient::join(&addr, "Alice").await?;
            alice.wait_for_spawn(2).await?;
            let (x, y, z) = alice.position;
            // Mid-jump: not on the ground.
            alice
                .send(&p::MovePlayerPos {
                    x,
                    y: y + 0.4,
                    z,
                    flags: 0,
                })
                .await?;
            let grass = Position::new(1, MIN_Y + 3, 0);
            dig(&mut alice, p::action::START_DESTROY_BLOCK, grass, 1).await?;
            alice.move_to(x, y, z).await?;
            tokio::time::sleep(Duration::from_millis(1000)).await;
            dig(&mut alice, p::action::STOP_DESTROY_BLOCK, grass, 2).await?;
            alice.process_until(|c, _| c.acked_sequence >= 2).await?;
            alice
                .process_until(|c, _| c.block_updates.iter().any(|(pos, _)| *pos == grass))
                .await?;
            let updates: Vec<i32> = alice
                .block_updates
                .iter()
                .filter(|(pos, _)| *pos == grass)
                .map(|(_, s)| *s)
                .collect();
            assert_eq!(
                updates,
                vec![0],
                "the block breaks once and is never sent back"
            );
            anyhow::Ok(())
        })
        .await?
    });
    server.stop();
    server.wait()?;
    result
}
