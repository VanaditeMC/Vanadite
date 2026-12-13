//! Survival over the socket, including combat between two tracked players and a restart.

use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
use vanadite_packets::{Packet, play as p};
use vanadite_protocol::VarInt;
use vanadite_server::{
    CommandSender,
    config::{Config, GameMode, GeneratorKind},
};
use vanadite_testclient::TestClient;

fn run<F: Future<Output = Result<()>>>(
    path: &Path,
    pvp: bool,
    scenario: impl FnOnce(String, CommandSender) -> F,
) -> Result<()> {
    let mut config = Config::default();
    config.server.bind = "127.0.0.1:0".parse()?;
    config.server.online_mode = false;
    config.server.view_distance = 3;
    config.server.simulation_distance = 3;
    config.server.default_game_mode = GameMode::Survival;
    config.server.pvp = pvp;
    config.world.generator = GeneratorKind::Flat;
    config.world.seed = "1".into();
    config.threads.region_workers = 2;
    config.threads.chunk_workers = 2;
    config.threads.network_workers = 2;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let server = vanadite_server::start(config, path)?;
    let result = rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(30),
            scenario(server.local_addr().to_string(), server.commands()),
        )
        .await
        .context("survival test timed out")?
    });
    server.stop();
    server.wait()?;
    result
}

async fn next<P: Packet>(client: &mut TestClient) -> Result<P> {
    loop {
        let raw = client.process().await?;
        if raw.id == P::ID {
            return Ok(P::from_body(&raw.body)?);
        }
    }
}

fn item(name: &str) -> i32 {
    vanadite_data::static_registry_id("minecraft:item", name).expect("item") as i32
}

async fn use_item(client: &mut TestClient, sequence: i32) -> Result<()> {
    client
        .send(&p::UseItem {
            hand: VarInt(0),
            sequence: VarInt(sequence),
            yaw: 0.,
            pitch: 0.,
        })
        .await
}

async fn fall(client: &mut TestClient, distance: f64) -> Result<()> {
    let (x, y, z) = client.position;
    client
        .send(&p::MovePlayerPos {
            x,
            y: y + distance,
            z,
            flags: 0,
        })
        .await?;
    client.move_to(x, y, z).await
}

#[test]
fn sprint_eat_and_restore_vitals_and_bowl_after_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), true, |addr, commands| async move {
        let mut alice = TestClient::join(&addr, "Alice").await?;
        let initial = next::<p::SetHealth>(&mut alice).await?;
        assert_eq!(
            (initial.health, initial.food.0, initial.saturation),
            (20., 20, 5.)
        );
        alice.wait_for_spawn(1).await?;
        assert!(commands.send("give Alice minecraft:mushroom_stew 1"));
        alice
            .process_until(|c, _| {
                c.inventory.get(&0) == Some(&(item("minecraft:mushroom_stew"), 1))
            })
            .await?;
        alice
            .send(&p::PlayerCommand {
                entity_id: VarInt(alice.entity_id),
                action: VarInt(p::player_command::START_SPRINTING),
                data: VarInt(0),
            })
            .await?;
        let (x, y, z) = alice.position;
        // Sixteen 16-block sprints drain all five saturation points and one food point.
        for _ in 0..8 {
            alice.move_to(x + 16., y, z).await?;
            alice.move_to(x, y, z).await?;
        }
        loop {
            let state = next::<p::SetHealth>(&mut alice).await?;
            if state.food.0 < 20 {
                assert_eq!((state.food.0, state.saturation), (19, 0.));
                break;
            }
        }
        use_item(&mut alice, 1).await?;
        loop {
            let event = next::<p::EntityEvent>(&mut alice).await?;
            if event.event == p::entity_event::USE_ITEM_COMPLETE {
                assert_eq!(event.entity_id, alice.entity_id);
                break;
            }
        }
        let state = next::<p::SetHealth>(&mut alice).await?;
        assert_eq!(state.food.0, 20);
        assert!((state.saturation - 7.2).abs() < 1e-4);
        assert_eq!(alice.inventory.get(&0), Some(&(item("minecraft:bowl"), 1)));
        Ok(())
    })?;
    run(dir.path(), true, |addr, _| async move {
        let mut alice = TestClient::join(&addr, "Alice").await?;
        let state = next::<p::SetHealth>(&mut alice).await?;
        alice.wait_for_spawn(1).await?;
        assert_eq!(state.food.0, 20);
        assert!((state.saturation - 7.2).abs() < 1e-4);
        assert_eq!(alice.inventory.get(&0), Some(&(item("minecraft:bowl"), 1)));
        Ok(())
    })
}

#[test]
fn fall_death_drops_inventory_once_and_respawn_resends_world() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), true, |addr, commands| async move {
        let mut alice = TestClient::join(&addr, "Alice").await?;
        alice.wait_for_spawn(1).await?;
        let spawn = alice.position;
        assert!(commands.send("give Alice minecraft:diamond 3"));
        alice
            .process_until(|c, _| c.inventory.get(&0) == Some(&(item("minecraft:diamond"), 3)))
            .await?;
        let respawn = p::ClientCommand {
            action: VarInt(p::client_command::PERFORM_RESPAWN),
        };
        alice.send(&respawn).await?;
        fall(&mut alice, 28.0).await?;
        let event = next::<p::DamageEvent>(&mut alice).await?;
        assert_eq!(event.entity_id.0, alice.entity_id);
        assert_eq!(
            Some(event.source_type.0 as u32),
            vanadite_data::synchronized_registry_id("minecraft:damage_type", "minecraft:fall")
        );
        assert_eq!(event.cause.0, 0);
        let state = next::<p::SetHealth>(&mut alice).await?;
        assert_eq!(state.health, 0.0);
        let death = next::<p::PlayerCombatKill>(&mut alice).await?;
        assert_eq!(death.player_id.0, alice.entity_id);
        let message = String::from_utf8_lossy(&death.message.0);
        assert!(message.contains("death.attack.fall") && message.contains("Alice"));
        let drop = next::<p::AddEntity>(&mut alice).await?;
        assert_eq!(
            Some(drop.entity_type.0 as u32),
            vanadite_data::static_registry_id("minecraft:entity_type", "minecraft:item")
        );
        assert!(alice.inventory.is_empty());
        alice.send(&respawn).await?;
        alice.send(&respawn).await?;
        let packet = next::<p::Respawn>(&mut alice).await?;
        let location = packet.spawn.death_location.expect("last death").pos;
        assert_eq!(location.y, spawn.1 as i32);
        alice.chunks.clear();
        alice.entities.clear();
        let state = next::<p::SetHealth>(&mut alice).await?;
        assert_eq!(
            (state.health, state.food.0, state.saturation),
            (20., 20, 5.)
        );
        alice.wait_for_spawn(1).await?;
        assert_eq!(alice.position, spawn);
        assert_eq!(alice.teleports, 2, "only one respawn");
        if !alice.entities.contains_key(&drop.entity_id.0) {
            alice
                .process_until(|c, _| c.entities.contains_key(&drop.entity_id.0))
                .await?;
        }
        assert_eq!(alice.entities.len(), 1);
        assert!(alice.inventory.is_empty());
        Ok(())
    })
}

async fn fight(addr: String, commands: CommandSender, pvp: bool) -> Result<()> {
    let mut alice = TestClient::join(&addr, "Alice").await?;
    alice.wait_for_spawn(1).await?;
    let mut bob = TestClient::join(&addr, "Bob").await?;
    bob.wait_for_spawn(1).await?;
    alice
        .process_until(|a, _| a.entities.contains_key(&bob.entity_id))
        .await?;
    assert!(commands.send("give Bob minecraft:iron_chestplate 1"));
    bob.process_until(|b, _| b.inventory.get(&0) == Some(&(item("minecraft:iron_chestplate"), 1)))
        .await?;
    use_item(&mut bob, 1).await?;
    bob.process_until(|b, _| b.inventory.get(&38) == Some(&(item("minecraft:iron_chestplate"), 1)))
        .await?;
    assert!(!bob.inventory.contains_key(&0));
    let attack = p::Attack {
        entity_id: VarInt(bob.entity_id),
    };
    let (x, y, z) = bob.position;
    alice.move_to(x + 5.0, y, z).await?;
    alice.send(&attack).await?;
    alice.chat("far hit").await?;
    alice
        .process_until(|c, _| c.messages.iter().any(|m| m.contains("far hit")))
        .await?;
    // Use observed movement as a game-thread barrier after the invalid hit.
    bob.process_until(|b, raw| {
        assert_ne!(raw.id, p::DamageEvent::ID, "out-of-reach hit");
        b.entities
            .get(&alice.entity_id)
            .is_some_and(|pos| pos.0 == x + 5.0)
    })
    .await?;
    alice.move_to(x + 2.0, y, z).await?;
    alice.send(&attack).await?;
    alice.send(&attack).await?;
    if !pvp {
        alice.chat("barrier").await?;
        alice
            .process_until(|c, _| c.messages.iter().any(|m| m.contains("barrier")))
            .await?;
        alice.move_to(x + 1.0, y, z).await?;
        bob.process_until(|b, raw| {
            assert_ne!(raw.id, p::DamageEvent::ID, "pvp was disabled");
            assert_ne!(raw.id, p::SetHealth::ID, "health changed");
            b.entities
                .get(&alice.entity_id)
                .is_some_and(|pos| pos.0 == x + 1.0)
        })
        .await?;
        return Ok(());
    }
    let worn = next::<p::SetPlayerInventory>(&mut bob).await?;
    assert_eq!((worn.slot.0, worn.item.damage), (38, 1));
    let motion = next::<p::SetEntityMotion>(&mut bob).await?;
    assert_eq!(motion.entity_id.0, bob.entity_id);
    assert!(motion.velocity.0 < 0.);
    let event = next::<p::DamageEvent>(&mut bob).await?;
    assert_eq!(event.cause.0, alice.entity_id + 1);
    assert_eq!(event.direct.0, event.cause.0);
    assert_eq!(
        Some(event.source_type.0 as u32),
        vanadite_data::synchronized_registry_id("minecraft:damage_type", "minecraft:player_attack")
    );
    let state = next::<p::SetHealth>(&mut bob).await?;
    // A bare-fist hit against six armour points. The repeated hit in the same tick is ignored.
    assert!((state.health - 19.22).abs() < 1e-4);
    Ok(())
}

#[test]
fn melee_is_range_checked_and_uses_armor_and_knockback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), true, |addr, commands| {
        fight(addr, commands, true)
    })
}

#[test]
fn pvp_off_rejects_attacks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    run(dir.path(), false, |addr, commands| {
        fight(addr, commands, false)
    })
}
