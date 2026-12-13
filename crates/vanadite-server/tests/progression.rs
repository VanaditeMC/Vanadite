//! Survival progression and item ownership over real connections and clean restarts.
use anyhow::Result;
use std::time::Duration;
use vanadite_packets::{Packet, play as p};
use vanadite_protocol::{Position, VarInt};
use vanadite_server::{
    CommandSender,
    config::{Config, GameMode, GeneratorKind},
};
use vanadite_testclient::TestClient;

fn run<F: Future<Output = Result<()>>>(
    dir: &std::path::Path,
    play: impl FnOnce(String, CommandSender) -> F,
) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let mut c = Config::default();
    assert_eq!(c.server.default_game_mode, GameMode::Survival);
    c.server.bind = "127.0.0.1:0".parse()?;
    c.server.online_mode = false;
    c.server.view_distance = 3;
    c.server.simulation_distance = 3;
    c.world.generator = GeneratorKind::Flat;
    c.threads.region_workers = 2;
    c.threads.chunk_workers = 2;
    c.threads.network_workers = 2;
    let server = vanadite_server::start(c, dir)?;
    let result = rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(30),
            play(server.local_addr().to_string(), server.commands()),
        )
        .await
    });
    server.stop();
    server.wait()?;
    result?
}

fn id(name: &str) -> i32 {
    vanadite_data::static_registry_id("minecraft:item", name).expect("item") as i32
}

async fn next<P: Packet>(client: &mut TestClient) -> Result<P> {
    loop {
        let r = client.process().await?;
        if r.id == P::ID {
            return Ok(P::from_body(&r.body)?);
        }
    }
}

async fn use_on(c: &mut TestClient, x: i32, y: i32, seq: i32) -> Result<()> {
    use_face(c, x, y, 1, seq).await
}
async fn use_face(c: &mut TestClient, x: i32, y: i32, face: i32, seq: i32) -> Result<()> {
    c.send(&p::UseItemOn {
        pos: Position::new(x, y, 0),
        hand: VarInt(0),
        face: VarInt(face),
        cursor_x: if face == 5 { 1.0 } else { 0.5 },
        cursor_y: if face == 5 { 0.5 } else { 1. },
        cursor_z: 0.5,
        inside: false,
        world_border_hit: false,
        sequence: VarInt(seq),
    })
    .await?;
    c.process_until(|c, _| c.acked_sequence >= seq).await
}

async fn dig(c: &mut TestClient, status: i32, pos: Position, seq: i32) -> Result<()> {
    c.send(&p::PlayerAction {
        status: VarInt(status),
        pos,
        face: 1,
        sequence: VarInt(seq),
    })
    .await
}

#[test]
fn mining_experience_and_enchanted_tool_survive_quick_reconnect_and_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Miner").await?;
        c.wait_for_spawn(1).await?;
        let (x, y, z) = c.position;
        c.move_to(x, y, z).await?;
        assert!(cmd.send("give Miner diamond_ore"));
        assert!(cmd.send("give Miner iron_pickaxe"));
        c.process_until(|c, _| c.inventory.len() == 2).await?;
        use_on(&mut c, 1, -61, 1).await?;
        c.send(&p::SetCarriedItem { slot: 1 }).await?;
        dig(
            &mut c,
            p::action::START_DESTROY_BLOCK,
            Position::new(1, -60, 0),
            2,
        )
        .await?;
        c.process_until(|c, _| c.acked_sequence >= 2).await?;
        tokio::time::sleep(Duration::from_millis(850)).await;
        dig(
            &mut c,
            p::action::STOP_DESTROY_BLOCK,
            Position::new(1, -60, 0),
            3,
        )
        .await?;
        let tool = next::<p::SetPlayerInventory>(&mut c).await?;
        assert_eq!(
            (tool.item.item, tool.item.damage),
            (id("minecraft:iron_pickaxe"), 1)
        );
        c.move_to(1.5, -60.0, 0.5).await?;
        let xp = next::<p::SetExperience>(&mut c).await?;
        assert!((1..=7).contains(&xp.total.0));
        c.process_until(|c, _| c.inventory.values().any(|s| s.0 == id("minecraft:diamond")))
            .await?;
        assert!(cmd.send("enchant Miner efficiency 3"));
        loop {
            let item = next::<p::SetPlayerInventory>(&mut c).await?.item;
            if item.item == id("minecraft:iron_pickaxe") {
                assert_eq!((item.damage, item.enchantments[0].1), (1, 3));
                break;
            }
        }
        assert!(cmd.send("xp add Miner 20 levels"));
        loop {
            let xp = next::<p::SetExperience>(&mut c).await?;
            if xp.level.0 >= 20 {
                break;
            }
        }
        let mut other = TestClient::join(&addr, "Miner").await?;
        other.wait_for_spawn(1).await?;
        assert_eq!(
            other.inventory.get(&1),
            Some(&(id("minecraft:iron_pickaxe"), 1))
        );
        assert_eq!(
            other
                .inventory
                .values()
                .filter(|s| s.0 == id("minecraft:diamond"))
                .map(|s| s.1)
                .sum::<i32>(),
            1
        );
        Ok(())
    })?;
    run(dir.path(), |addr, _| async move {
        let mut c = TestClient::join(&addr, "Miner").await?;
        let item = loop {
            let s = next::<p::SetPlayerInventory>(&mut c).await?;
            if s.slot.0 == 1 {
                break s.item;
            }
        };
        assert_eq!(
            (item.item, item.damage, item.enchantments[0].1),
            (id("minecraft:iron_pickaxe"), 1, 3)
        );
        assert!(next::<p::SetExperience>(&mut c).await?.level.0 >= 20);
        Ok(())
    })
}

async fn check_regions(c: &mut TestClient, n: i32) -> Result<()> {
    let expected = format!("Regions: {n} with 2 players");
    for _ in 0..5 {
        c.messages.clear();
        c.command("vanadite status").await?;
        c.process_until(|c, _| c.messages.iter().any(|m| m.contains("Regions: ")))
            .await?;
        if c.messages.iter().any(|m| m.contains(&expected)) {
            return Ok(());
        }
    }
    anyhow::bail!("Expected {expected}, received {:?}", c.messages)
}

#[test]
fn region_split_closes_remote_chest_and_merge_restores_viewers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut a = TestClient::join(&addr, "Scout").await?;
        let mut b = TestClient::join(&addr, "Keeper").await?;
        a.wait_for_spawn(1).await?;
        b.wait_for_spawn(1).await?;
        assert!(cmd.send("op Scout"));
        a.process_until(|c, _| c.op_level == Some(4)).await?;
        check_regions(&mut a, 1).await?;
        assert!(cmd.send("give Scout chest"));
        assert!(cmd.send("give Scout iron_ingot 31"));
        a.process_until(|c, _| c.inventory.len() == 2).await?;
        use_on(&mut a, 2, -61, 1).await?;
        let chest = open_chest(&mut a, 2, 2).await?;
        a.click(chest, 55, 0, p::click::QUICK_MOVE).await?;
        let expected = (id("minecraft:iron_ingot"), 31);
        assert_eq!(a.slot(0), expected);
        open_chest(&mut b, 2, 1).await?;
        assert_eq!(b.slot(0), expected);
        assert!(cmd.send("tp Keeper -512 -60 0"));
        next::<p::ClientboundContainerClose>(&mut b).await?;
        if b.position.0 > -500. {
            b.process_until(|c, _| c.position.0 < -500.).await?;
        }
        b.wait_for_spawn(1).await?;
        check_regions(&mut a, 2).await?;
        assert!(cmd.send("save-all"));
        a.click(chest, 0, 0, p::click::QUICK_MOVE).await?;
        assert_eq!(a.slot(0), (0, 0));
        assert!(cmd.send("tp Keeper 0 -60 0"));
        b.process_until(|c, _| c.position.0 > -1.).await?;
        b.wait_for_spawn(1).await?;
        check_regions(&mut a, 1).await?;
        open_chest(&mut b, 2, 2).await?;
        assert_eq!(b.slot(0), (0, 0));
        Ok(())
    })?;
    run(dir.path(), |addr, _| async move {
        let mut a = TestClient::join(&addr, "Scout").await?;
        a.wait_for_spawn(1).await?;
        open_chest(&mut a, 2, 3).await?;
        assert_eq!(a.slot(0), (0, 0));
        assert_eq!(
            (27..63)
                .map(|s| a.slot(s))
                .filter(|s| s.0 == id("minecraft:iron_ingot"))
                .map(|s| s.1)
                .sum::<i32>(),
            31
        );
        Ok(())
    })
}

#[test]
fn interrupted_save_replays_all_records_and_reports_failure() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("world");
    let blocker = root.join("drops.vnd.tmp");
    let fault = blocker.clone();
    let result = run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Backup").await?;
        c.wait_for_spawn(1).await?;
        for line in [
            "give Backup barrel",
            "give Backup diamond 11",
            "give Backup emerald 7",
            "gamerule spawn_mobs false",
        ] {
            assert!(cmd.send(line));
        }
        c.process_until(|c, _| c.inventory.len() == 3).await?;
        use_on(&mut c, 2, -61, 1).await?;
        let barrel = open_chest(&mut c, 2, 2).await?;
        c.click(barrel, 55, 0, p::click::QUICK_MOVE).await?;
        assert_eq!(c.slot(0), (id("minecraft:diamond"), 11));
        std::fs::create_dir(&fault)?;
        assert!(cmd.send("kill Backup"));
        next::<p::PlayerCombatKill>(&mut c).await?;
        c.process_until(|c, _| !c.entities.is_empty()).await?;
        Ok(())
    });
    let err = result.expect_err("the blocked save must fail");
    assert!(err.to_string().contains("checkpoint failed"), "{err}");
    let journal = root.join("checkpoint.vnd");
    assert!(journal.exists());
    assert!(vanadite_vwf::VwfWorld::open(&root).is_err());
    assert!(journal.exists());
    std::fs::remove_dir(blocker)?;
    {
        let vwf = vanadite_vwf::VwfWorld::open(&root)?;
        assert!(!journal.exists());
        assert!(!vwf.load_level()?.expect("level").spawn_mobs);
        let drops = vwf.load_drops()?;
        assert_eq!(
            drops
                .iter()
                .filter(|d| d.item == "minecraft:emerald")
                .map(|d| d.amount)
                .sum::<u32>(),
            7
        );
        assert!(drops.iter().all(|d| d.item != "minecraft:diamond"));
    }
    run(dir.path(), |addr, _| async move {
        let mut c = TestClient::join(&addr, "Backup").await?;
        next::<p::PlayerCombatKill>(&mut c).await?;
        c.send(&p::ClientCommand { action: VarInt(0) }).await?;
        next::<p::Respawn>(&mut c).await?;
        c.wait_for_spawn(1).await?;
        open_chest(&mut c, 2, 3).await?;
        assert_eq!(c.slot(0), (id("minecraft:diamond"), 11));
        assert!((27..63).all(|s| c.slot(s).0 != id("minecraft:diamond")));
        Ok(())
    })
}

#[test]
fn hopper_moves_between_shared_windows_and_resumes_after_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut a = TestClient::join(&addr, "Loader").await?;
        let mut b = TestClient::join(&addr, "Receiver").await?;
        a.wait_for_spawn(1).await?;
        b.wait_for_spawn(1).await?;
        for line in [
            "give Loader barrel 2",
            "give Loader hopper",
            "give Loader emerald 8",
        ] {
            assert!(cmd.send(line));
        }
        a.process_until(|c, _| c.inventory.len() == 3).await?;
        use_on(&mut a, 2, -61, 1).await?;
        a.send(&p::PlayerInput {
            flags: p::input::SHIFT,
        })
        .await?;
        a.send(&p::SetCarriedItem { slot: 1 }).await?;
        use_on(&mut a, 2, -60, 2).await?;
        wait_block(&mut a, 2, -59, 0, "minecraft:hopper").await?;
        a.send(&p::SetCarriedItem { slot: 0 }).await?;
        use_on(&mut a, 2, -59, 3).await?;
        a.send(&p::PlayerInput { flags: 0 }).await?;
        open_chest(&mut b, 2, 1).await?;
        use_on(&mut a, 2, -58, 4).await?;
        if a.window.is_none() {
            a.process_until(|c, _| c.window.is_some()).await?;
        }
        let top = a.window.as_ref().expect("top").0;
        a.click(top, 56, 0, p::click::QUICK_MOVE).await?;
        b.process_until(|c, _| c.slot(0).1 >= 2).await?;
        assert_eq!(b.slot(0).0, id("minecraft:emerald"));
        assert!(b.slot(0).1 < 8);
        Ok(())
    })?;
    run(dir.path(), |addr, _| async move {
        let mut b = TestClient::join(&addr, "Receiver").await?;
        b.wait_for_spawn(1).await?;
        open_chest(&mut b, 2, 2).await?;
        if b.slot(0).1 < 8 {
            b.process_until(|c, _| c.slot(0).1 >= 8).await?;
        }
        assert_eq!(b.slot(0), (id("minecraft:emerald"), 8));
        use_on(&mut b, 2, -59, 3).await?;
        if b.window.as_ref().is_none_or(|w| w.1.len() != 41) {
            b.process_until(|c, _| c.window.as_ref().is_some_and(|w| w.1.len() == 41))
                .await?;
        }
        assert!((0..5).all(|s| b.slot(s) == (0, 0)));
        use_on(&mut b, 2, -58, 4).await?;
        if b.window.as_ref().is_none_or(|w| w.1.len() != 63) {
            b.process_until(|c, _| c.window.as_ref().is_some_and(|w| w.1.len() == 63))
                .await?;
        }
        assert!((0..27).all(|s| b.slot(s) == (0, 0)));
        Ok(())
    })
}

async fn open_chest(c: &mut TestClient, x: i32, seq: i32) -> Result<i32> {
    let before = c.opened.len();
    use_on(c, x, -60, seq).await?;
    if c.opened.len() == before {
        c.process_until(|c, _| c.opened.len() > before).await?;
    }
    let id = c.opened[before].0;
    if c.window.as_ref().is_none_or(|w| w.0 != id) {
        c.process_until(|c, _| c.window.as_ref().is_some_and(|w| w.0 == id))
            .await?;
    }
    Ok(id)
}

#[test]
fn shared_and_private_chests_with_two_viewers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut a = TestClient::join(&addr, "Alice").await?;
        let mut b = TestClient::join(&addr, "Bob").await?;
        a.wait_for_spawn(1).await?;
        b.wait_for_spawn(1).await?;
        for line in [
            "give Alice chest",
            "give Alice ender_chest",
            "give Alice emerald 11",
            "give Alice gold_ingot 7",
        ] {
            assert!(cmd.send(line))
        }
        a.process_until(|c, _| c.inventory.len() == 4).await?;
        use_on(&mut a, 2, -61, 1).await?;
        a.send(&p::SetCarriedItem { slot: 1 }).await?;
        use_on(&mut a, -2, -61, 2).await?;
        let first = open_chest(&mut a, 2, 3).await?;
        let second = open_chest(&mut b, 2, 4).await?;
        let gems = (id("minecraft:emerald"), 11);
        a.click(first, 56, 0, p::click::QUICK_MOVE).await?;
        assert_eq!(a.slot(0), gems);
        b.process_until(|c, _| c.slot(0) == gems).await?;
        b.click(second, 0, 0, p::click::QUICK_MOVE).await?;
        a.process_until(|c, _| c.slot(0) == (0, 0)).await?;
        assert!((27..63).any(|s| b.slot(s) == gems));
        let personal = open_chest(&mut a, -2, 5).await?;
        a.click(personal, 57, 0, p::click::QUICK_MOVE).await?;
        assert_eq!(a.slot(0), (id("minecraft:gold_ingot"), 7));
        open_chest(&mut b, -2, 6).await?;
        assert_eq!(b.slot(0), (0, 0));
        Ok(())
    })?;
    run(dir.path(), |addr, _| async move {
        let mut a = TestClient::join(&addr, "Alice").await?;
        a.wait_for_spawn(1).await?;
        open_chest(&mut a, -2, 7).await?;
        assert_eq!(a.slot(0), (id("minecraft:gold_ingot"), 7));
        open_chest(&mut a, 2, 8).await?;
        assert_eq!(a.slot(0), (0, 0));
        Ok(())
    })
}

async fn wait_block(c: &mut TestClient, x: i32, y: i32, z: i32, name: &str) -> Result<()> {
    let pos = Position::new(x, y, z);
    let at = |c: &TestClient| {
        c.block_updates
            .iter()
            .rev()
            .find(|(p, _)| *p == pos)
            .is_some_and(|(_, s)| vanadite_data::BlockState(*s as u32).block().name == name)
    };
    if !at(c) {
        c.process_until(|c, _| at(c)).await?;
    }
    Ok(())
}

#[test]
fn till_plant_fertilise_and_irrigate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Farmer").await?;
        c.wait_for_spawn(1).await?;
        for line in [
            "gamerule random_tick_speed 0",
            "give Farmer stone_hoe",
            "give Farmer wheat_seeds",
            "give Farmer bone_meal 4",
            "give Farmer water_bucket",
            "weather rain 30s",
        ] {
            assert!(cmd.send(line))
        }
        c.process_until(|c, _| c.inventory.len() == 4).await?;
        loop {
            let event = next::<p::GameEvent>(&mut c).await?;
            if event.event == p::game_event::START_RAIN {
                break;
            }
        }
        use_on(&mut c, 1, -61, 1).await?;
        wait_block(&mut c, 1, -61, 0, "minecraft:farmland").await?;
        c.send(&p::SetCarriedItem { slot: 1 }).await?;
        use_on(&mut c, 1, -61, 2).await?;
        wait_block(&mut c, 1, -60, 0, "minecraft:wheat").await?;
        c.send(&p::SetCarriedItem { slot: 2 }).await?;
        for seq in 3..7 {
            use_on(&mut c, 1, -60, seq).await?;
        }
        let ripe = vanadite_data::default_state("minecraft:wheat").with("age", "7");
        let done = |c: &TestClient| {
            c.block_updates
                .iter()
                .any(|(pos, s)| *pos == Position::new(1, -60, 0) && *s == ripe.0 as i32)
        };
        if !done(&c) {
            c.process_until(|c, _| done(c)).await?;
        }
        c.send(&p::SetCarriedItem { slot: 3 }).await?;
        use_on(&mut c, -2, -61, 7).await?;
        wait_block(&mut c, -2, -60, 0, "minecraft:water").await?;
        wait_block(&mut c, -2, -60, 1, "minecraft:water").await?;
        assert_eq!(c.inventory.get(&3), Some(&(id("minecraft:bucket"), 1)));
        Ok(())
    })
}

#[test]
fn unsupported_sand_settles_and_water_hardens_lava() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Builder").await?;
        c.wait_for_spawn(1).await?;
        for line in [
            "give Builder sand",
            "give Builder lava_bucket",
            "give Builder water_bucket",
            "give Builder dirt 2",
        ] {
            assert!(cmd.send(line))
        }
        c.process_until(|c, _| c.inventory.len() == 4).await?;
        c.send(&p::SetCarriedItem { slot: 3 }).await?;
        use_on(&mut c, 1, -61, 1).await?;
        use_on(&mut c, 1, -60, 2).await?;
        c.send(&p::SetCarriedItem { slot: 0 }).await?;
        use_face(&mut c, 1, -59, 5, 3).await?;
        wait_block(&mut c, 2, -60, 0, "minecraft:sand").await?;
        c.send(&p::SetCarriedItem { slot: 1 }).await?;
        use_on(&mut c, -2, -61, 4).await?;
        c.send(&p::SetCarriedItem { slot: 2 }).await?;
        use_on(&mut c, -3, -61, 5).await?;
        wait_block(&mut c, -2, -60, 0, "minecraft:obsidian").await?;
        Ok(())
    })
}

#[test]
fn recipe_book_places_max_and_cursor_is_recovered_after_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Crafter").await?;
        c.process_until(|_, p| p.id == vanadite_packets::ids::play::clientbound::RECIPE_BOOK_ADD)
            .await?;
        c.wait_for_spawn(1).await?;
        assert!(cmd.send("give Crafter oak_log 3"));
        c.process_until(|c, _| !c.inventory.is_empty()).await?;
        let recipe = vanadite_data::gameplay::recipes()
            .iter()
            .position(|(id, _)| id == "minecraft:oak_planks")
            .expect("recipe");
        c.send(&p::PlaceRecipe {
            container_id: VarInt(0),
            recipe: VarInt(recipe as i32),
            max_items: true,
        })
        .await?;
        c.process_until(|c, _| c.window.is_some()).await?;
        assert_eq!(c.slot(0), (id("minecraft:oak_planks"), 4));
        c.click(0, 0, 0, p::click::PICKUP).await?;
        assert_eq!(
            c.window.as_ref().map(|w| w.2),
            Some((id("minecraft:oak_planks"), 4))
        );
        Ok(())
    })?;
    run(dir.path(), |addr, _| async move {
        let mut c = TestClient::join(&addr, "Crafter").await?;
        c.wait_for_spawn(1).await?;
        assert_eq!(c.inventory.len(), 2);
        for pair in [
            (id("minecraft:oak_planks"), 4),
            (id("minecraft:oak_log"), 2),
        ] {
            assert!(c.inventory.values().any(|s| *s == pair));
        }
        Ok(())
    })
}

#[test]
fn death_drops_survive_stop_and_keep_inventory_is_persistent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Survivor").await?;
        c.wait_for_spawn(1).await?;
        for line in [
            "give Survivor apple 5",
            "xp add Survivor 10 levels",
            "kill Survivor",
        ] {
            assert!(cmd.send(line))
        }
        next::<p::PlayerCombatKill>(&mut c).await?;
        assert!(cmd.send("gamerule keep_inventory true"));
        c.process_until(|c, _| !c.entities.is_empty()).await?;
        Ok(())
    })?;
    let world = vanadite_vwf::VwfWorld::open(dir.path().join("world"))?;
    assert!(world.load_level()?.expect("level").keep_inventory);
    let drops = world.load_drops()?;
    assert_eq!(
        drops
            .iter()
            .filter(|d| d.item == "minecraft:apple")
            .map(|d| d.amount)
            .sum::<u32>(),
        5
    );
    assert_eq!(
        drops
            .iter()
            .filter(|d| d.item.is_empty())
            .map(|d| d.amount)
            .sum::<u32>(),
        70
    );
    drop(world);
    run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Survivor").await?;
        next::<p::PlayerCombatKill>(&mut c).await?;
        c.send(&p::ClientCommand { action: VarInt(0) }).await?;
        next::<p::Respawn>(&mut c).await?;
        c.wait_for_spawn(1).await?;
        assert!(cmd.send("give Survivor diamond 3"));
        c.process_until(|c, _| {
            c.inventory
                .values()
                .any(|s| *s == (id("minecraft:diamond"), 3))
        })
        .await?;
        assert!(cmd.send("kill Survivor"));
        next::<p::PlayerCombatKill>(&mut c).await?;
        c.send(&p::ClientCommand { action: VarInt(0) }).await?;
        next::<p::Respawn>(&mut c).await?;
        next::<p::SetExperience>(&mut c).await?;
        assert!(
            c.inventory
                .values()
                .any(|s| *s == (id("minecraft:diamond"), 3))
        );
        Ok(())
    })
}

async fn entity(c: &mut TestClient, kind: &str) -> Result<p::AddEntity> {
    let id =
        vanadite_data::static_registry_id("minecraft:entity_type", kind).expect("entity") as i32;
    loop {
        let added = next::<p::AddEntity>(c).await?;
        if added.entity_type.0 == id {
            return Ok(added);
        }
    }
}

#[test]
fn breeding_consumes_food_once_and_persists_family() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Herder").await?;
        c.wait_for_spawn(1).await?;
        for line in [
            "gamerule spawn_mobs false",
            "give Herder wheat 3",
            "summon cow 2 -60 0",
            "summon cow 2 -60 1",
        ] {
            assert!(cmd.send(line));
        }
        let a = entity(&mut c, "minecraft:cow").await?;
        let b = entity(&mut c, "minecraft:cow").await?;
        for entity_id in [a.entity_id, a.entity_id, b.entity_id] {
            c.send(&p::Interact {
                entity_id,
                hand: VarInt(0),
                location: p::Vec3(0., 0.9, 0.),
                secondary: false,
            })
            .await?;
        }
        let calf = entity(&mut c, "minecraft:cow").await?;
        assert_ne!(calf.entity_id, a.entity_id);
        assert_eq!(c.inventory.get(&0), Some(&(id("minecraft:wheat"), 1)));
        Ok(())
    })?;
    let level = vanadite_vwf::VwfWorld::open(dir.path().join("world"))?
        .load_level()?
        .expect("level");
    assert!(!level.spawn_mobs);
    assert_eq!(level.mobs.len(), 3);
    assert_eq!(level.mobs.iter().filter(|m| m.age < 0).count(), 1);
    assert_eq!(
        level
            .mobs
            .iter()
            .filter(|m| m.age > 0 && m.love == 0)
            .count(),
        2
    );
    run(dir.path(), |addr, _| async move {
        let mut c = TestClient::join(&addr, "Herder").await?;
        for _ in 0..3 {
            entity(&mut c, "minecraft:cow").await?;
        }
        Ok(())
    })
}

#[test]
fn zombie_pursuit_and_melee_loot() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Hunter").await?;
        c.wait_for_spawn(1).await?;
        for line in [
            "time set midnight",
            "gamerule advance_time false",
            "gamerule spawn_mobs false",
            "give Hunter netherite_sword",
            "summon zombie 7 -60 0",
        ] {
            assert!(cmd.send(line));
        }
        let zombie = entity(&mut c, "minecraft:zombie").await?;
        let hit = next::<p::DamageEvent>(&mut c).await?;
        assert_eq!(hit.cause.0, zombie.entity_id.0 + 1);
        assert!(next::<p::SetHealth>(&mut c).await?.health < 20.);
        for _ in 0..3 {
            // Knockback pushes the zombie away; hit again once it is back within reach.
            c.process_until(|c, _| {
                c.entities
                    .get(&zombie.entity_id.0)
                    .is_some_and(|z| (z.0 - c.position.0).hypot(z.2 - c.position.2) < 2.5)
            })
            .await?;
            c.send(&p::Attack {
                entity_id: zombie.entity_id,
            })
            .await?;
            loop {
                let event = next::<p::DamageEvent>(&mut c).await?;
                if event.entity_id == zombie.entity_id {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
        c.process_until(|c, _| !c.entities.contains_key(&zombie.entity_id.0))
            .await?;
        // Three independent orbs (3 + 1 + 1), collected in any order.
        let mut previous = 0;
        for _ in 0..3 {
            let xp = next::<p::SetExperience>(&mut c).await?.total.0;
            assert!(matches!(xp - previous, 1 | 3));
            previous = xp;
        }
        assert_eq!(previous, 5);
        Ok(())
    })
}

#[test]
fn natural_night_spawn_keeps_distance() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut c = TestClient::join(&addr, "Watcher").await?;
        c.wait_for_spawn(1).await?;
        assert!(cmd.send("time set midnight"));
        let z = entity(&mut c, "minecraft:zombie").await?;
        assert!((c.position.0 - z.x).hypot(c.position.2 - z.z) > 24.);
        Ok(())
    })
}

fn sound_id(name: &str) -> i32 {
    vanadite_data::static_registry_id("minecraft:sound_event", name).expect("sound") as i32 + 1
}

/// Collects sounds (registry id + 1) and death events of `entity` until `deadline`.
async fn listen(
    c: &mut TestClient,
    entity: i32,
    deadline: tokio::time::Instant,
) -> Result<(Vec<i32>, u32)> {
    let mut sounds = Vec::new();
    let mut deaths = 0;
    c.process_until(|_, r| {
        if r.id == p::SoundAt::ID
            && let Ok(s) = p::SoundAt::from_body(&r.body)
        {
            sounds.push(s.sound.0);
        }
        if r.id == p::EntityEvent::ID
            && let Ok(e) = p::EntityEvent::from_body(&r.body)
            && e.entity_id == entity
            && e.event == p::entity_event::DEATH
        {
            deaths += 1;
        }
        tokio::time::Instant::now() >= deadline
    })
    .await?;
    Ok((sounds, deaths))
}

#[test]
fn zombie_hits_and_death_are_heard_once_by_attacker_and_watcher() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut hunter = TestClient::join(&addr, "Hunter").await?;
        hunter.wait_for_spawn(1).await?;
        let mut watcher = TestClient::join(&addr, "Watcher").await?;
        watcher.wait_for_spawn(1).await?;
        for line in [
            "gamerule spawn_mobs false",
            "time set midnight",
            "gamerule advance_time false",
            "give Hunter netherite_sword",
            "summon zombie 2 -60 0",
        ] {
            assert!(cmd.send(line));
        }
        let zombie = entity(&mut hunter, "minecraft:zombie").await?.entity_id.0;
        entity(&mut watcher, "minecraft:zombie").await?;
        tokio::time::sleep(Duration::from_millis(1100)).await;

        let hurt = sound_id("minecraft:entity.zombie.hurt");
        let death = sound_id("minecraft:entity.zombie.death");
        let strong = sound_id("minecraft:entity.player.attack.strong");
        let mut heard: [Vec<i32>; 2] = [Vec::new(), Vec::new()];
        let mut death_events = [0, 0];
        let mut hits = 0;
        while !heard[0].contains(&death) && hits < 5 {
            hunter
                .send(&p::Attack {
                    entity_id: VarInt(zombie),
                })
                .await?;
            hits += 1;
            // Past the 10 invulnerable ticks and the attack cooldown.
            let deadline = tokio::time::Instant::now() + Duration::from_millis(1100);
            let (sounds, deaths) = listen(&mut hunter, zombie, deadline).await?;
            heard[0].extend(sounds);
            death_events[0] += deaths;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let (sounds, deaths) = listen(&mut watcher, zombie, deadline).await?;
        heard[1].extend(sounds);
        death_events[1] += deaths;
        let count = |i: usize, s: i32| heard[i].iter().filter(|x| **x == s).count();
        for i in 0..2 {
            assert_eq!(
                count(i, strong),
                3,
                "one charged attack sound per hit, client {i}"
            );
            // Netherite sword: 9 damage, 7.56 after the zombie's armour, so the third hit kills.
            assert_eq!(
                count(i, hurt),
                2,
                "one hurt sound per non-lethal hit, client {i}"
            );
            assert_eq!(count(i, death), 1, "one death sound, client {i}");
        }
        assert_eq!(death_events, [1, 1], "one death animation");
        // The body disappears after the death animation.
        hunter
            .process_until(|c, _| !c.entities.contains_key(&zombie))
            .await?;
        Ok(())
    })
}

#[test]
fn others_hear_placing_breaking_and_footsteps_but_not_the_player_themself() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), |addr, cmd| async move {
        let mut builder = TestClient::join(&addr, "Builder").await?;
        builder.wait_for_spawn(1).await?;
        let mut listener = TestClient::join(&addr, "Listener").await?;
        listener.wait_for_spawn(1).await?;
        let (x, y, z) = builder.position;
        builder.move_to(x, y, z).await?;
        assert!(cmd.send("give Builder dirt 4"));
        builder
            .process_until(|c, _| !c.inventory.is_empty())
            .await?;

        let dirt = vanadite_data::gameplay::block_sounds("minecraft:dirt").expect("dirt");
        let grass = vanadite_data::gameplay::block_sounds("minecraft:grass_block").expect("grass");
        let place = sound_id(&dirt.place_sound);
        let step = sound_id(&grass.step_sound);
        let dirt_state = vanadite_data::default_state("minecraft:dirt").0 as i32;

        // Place dirt on the grass at x = 2, then break it in creative mode.
        use_on(&mut builder, 2, -61, 1).await?;
        assert!(cmd.send("gamemode creative Builder"));
        builder
            .process_until(|c, r| r.id == p::GameEvent::ID && c.acked_sequence >= 1)
            .await?;
        dig(
            &mut builder,
            p::action::START_DESTROY_BLOCK,
            Position::new(2, -60, 0),
            2,
        )
        .await?;
        builder.process_until(|c, _| c.acked_sequence >= 2).await?;
        // Walk three blocks along the ground: 3 * 0.6 = 1.8 step distance, one footstep.
        for i in 1..=15 {
            builder.move_to(x - f64::from(i) * 0.2, y, z).await?;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;

        let mut other = (Vec::new(), Vec::new());
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        listener
            .process_until(|c, r| {
                let _ = c;
                if r.id == p::SoundAt::ID
                    && let Ok(s) = p::SoundAt::from_body(&r.body)
                {
                    other.0.push(s.sound.0);
                }
                if r.id == p::LevelEvent::ID
                    && let Ok(e) = p::LevelEvent::from_body(&r.body)
                {
                    other.1.push((e.event, e.data));
                }
                tokio::time::Instant::now() >= deadline
            })
            .await?;
        let mut own = (Vec::new(), Vec::new());
        let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
        builder
            .process_until(|c, r| {
                let _ = c;
                if r.id == p::SoundAt::ID
                    && let Ok(s) = p::SoundAt::from_body(&r.body)
                {
                    own.0.push(s.sound.0);
                }
                if r.id == p::LevelEvent::ID
                    && let Ok(e) = p::LevelEvent::from_body(&r.body)
                {
                    own.1.push((e.event, e.data));
                }
                tokio::time::Instant::now() >= deadline
            })
            .await?;

        assert_eq!(
            other.0.iter().filter(|s| **s == place).count(),
            1,
            "{other:?}"
        );
        assert_eq!(
            other.1,
            vec![(p::level_event::BLOCK_DESTROYED, dirt_state)],
            "the listener sees the block break once"
        );
        assert!(
            other.0.contains(&step),
            "the listener hears the footsteps: {other:?}"
        );
        assert!(
            own.0.is_empty() && own.1.is_empty(),
            "the builder hears itself locally: {own:?}"
        );
        Ok(())
    })
}

#[test]
fn shulker_box_keeps_its_contents_when_broken_moved_and_saved() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let has = |c: &TestClient, name: &str| c.inventory.values().any(|(i, _)| *i == id(name));
    run(dir.path(), |addr, cmd| async move {
        let mut a = TestClient::join(&addr, "Alice").await?;
        a.wait_for_spawn(1).await?;
        for line in [
            "give Alice red_shulker_box",
            "give Alice emerald 11",
            "give Alice netherite_pickaxe",
        ] {
            assert!(cmd.send(line));
        }
        a.process_until(|c, _| c.inventory.len() == 3).await?;
        use_on(&mut a, 2, -61, 1).await?;
        let window = open_chest(&mut a, 2, 2).await?;
        a.click(window, 55, 0, p::click::QUICK_MOVE).await?;
        assert_eq!(a.slot(0), (id("minecraft:emerald"), 11));
        a.send(&p::ServerboundContainerClose {
            container_id: VarInt(window),
        })
        .await?;
        // Mine it with the pickaxe and pick the box up.
        a.send(&p::SetCarriedItem { slot: 2 }).await?;
        let pos = Position::new(2, -60, 0);
        dig(&mut a, p::action::START_DESTROY_BLOCK, pos, 3).await?;
        tokio::time::sleep(Duration::from_millis(600)).await;
        dig(&mut a, p::action::STOP_DESTROY_BLOCK, pos, 4).await?;
        a.move_to(2.5, -60.0, 0.5).await?;
        a.process_until(|c, _| has(c, "minecraft:red_shulker_box"))
            .await?;
        // Place it elsewhere: the emeralds are inside.
        a.send(&p::SetCarriedItem { slot: 0 }).await?;
        use_on(&mut a, -1, -61, 5).await?;
        open_chest(&mut a, -1, 6).await?;
        assert_eq!(a.slot(0), (id("minecraft:emerald"), 11));
        a.send(&p::ServerboundContainerClose {
            container_id: VarInt(a.window.as_ref().map_or(0, |w| w.0)),
        })
        .await?;
        // Break it again and keep it in the inventory over a restart.
        a.send(&p::SetCarriedItem { slot: 2 }).await?;
        let pos = Position::new(-1, -60, 0);
        dig(&mut a, p::action::START_DESTROY_BLOCK, pos, 7).await?;
        tokio::time::sleep(Duration::from_millis(600)).await;
        dig(&mut a, p::action::STOP_DESTROY_BLOCK, pos, 8).await?;
        a.move_to(-0.5, -60.0, 0.5).await?;
        a.process_until(|c, _| has(c, "minecraft:red_shulker_box"))
            .await?;
        Ok(())
    })?;
    run(dir.path(), |addr, _| async move {
        let mut a = TestClient::join(&addr, "Alice").await?;
        a.wait_for_spawn(1).await?;
        a.process_until(|c, _| has(c, "minecraft:red_shulker_box"))
            .await?;
        a.send(&p::SetCarriedItem { slot: 0 }).await?;
        use_on(&mut a, 2, -61, 1).await?;
        open_chest(&mut a, 2, 2).await?;
        assert_eq!(a.slot(0), (id("minecraft:emerald"), 11));
        Ok(())
    })
}
