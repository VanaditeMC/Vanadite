//! Container windows: the player inventory with its 2×2 crafting grid, crafting tables, chests
//! and furnaces. Clicks are applied on the game thread with vanilla semantics; the server is
//! authoritative and resends the whole window after every click.

mod hopper;
use std::collections::HashMap;

use vanadite_packets::play::{self as p, ItemStack, click};
use vanadite_protocol::VarInt;
use vanadite_protocol::nbt::Text;
use vanadite_world::BlockPos;

use super::Game;
use super::crafting::{Stack, craft, crafting_remainder, insert_stack, max_stack};
use super::player::{Item, Player, item_name};
use crate::config::GameMode;

/// Kinds of windows besides the inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    Crafting,
    EnderChest,
    ShulkerBox,
    Hopper,
    /// A chest-like container with this many rows of nine slots.
    Chest(u8),
    /// A furnace; the recipe type it cooks (`minecraft:smelting`...).
    Furnace(&'static str),
}

impl MenuKind {
    fn shared(self) -> bool {
        matches!(
            self,
            Self::Chest(_) | Self::Hopper | Self::ShulkerBox | Self::Furnace(_)
        )
    }
}

/// A window the player has open.
#[derive(Debug, Clone)]
pub struct OpenMenu {
    pub id: u8,
    pub kind: MenuKind,
    pub pos: BlockPos,
    /// The 3×3 grid of a crafting table (it belongs to the player while the window is open).
    pub grid: Vec<Option<Stack>>,
    /// The other half of a double chest.
    pub second: Option<BlockPos>,
    /// Pin the backing chunks while the menu can transfer items. A background unload
    /// must never race a move between a player slot and a block entity.
    _chunks: Vec<std::sync::Arc<vanadite_world::ChunkEntry>>,
    block: &'static str,
}

impl Player {
    /// VWF menu slots 46..72 hold the ender chest, 73 the cursor and 74..82 the
    /// crafting table. Shared container contents only live in their own chunks.
    pub(super) fn saved_menu_items(&self) -> Vec<(u8, String, u8)> {
        self.ender_chest
            .iter()
            .chain(std::iter::once(&self.cursor))
            .chain(self.menu.iter().flat_map(|m| &m.grid))
            .enumerate()
            .filter_map(|(i, slot)| {
                let (item, count) = (*slot)?;
                Some((46 + i as u8, item.saved_name()?, count.clamp(1, 99) as u8))
            })
            .collect()
    }

    pub(super) fn restore_menu_item(&mut self, slot: u8, item: Item, count: i32) {
        match slot {
            46..=72 => self.ender_chest[usize::from(slot - 46)] = Some((item, count)),
            1..=4 | 73..=82 => self.pending_drops.push((item, count)),
            _ => {}
        }
    }

    /// Restore the crafting grids and cursor after all ordinary slots have been
    /// loaded, before the login packet. Only genuine overflow becomes a drop.
    pub(super) fn return_restored_items(&mut self) {
        for (item, n) in std::mem::take(&mut self.pending_drops) {
            let left = insert_stack(&mut self.inventory[9..45], item, n);
            if left > 0 {
                self.pending_drops.push((item, left));
            }
        }
    }
}

/// A container block's contents (chests, barrels, furnaces), shared between players.
#[derive(Debug, Clone, Default)]
pub struct Container {
    pub slots: Vec<Option<Stack>>,
    /// Furnace state: remaining burn ticks, burn ticks of the current fuel, cooking progress,
    /// total cooking time.
    pub furnace: [u32; 4],
    /// Smelting experience in thousandths, retained until the output is taken.
    experience: u32,
    cooldown: u8,
}

/// Where a window slot's item lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// A slot of the player inventory (menu numbering of the inventory window).
    Inv(usize),
    /// A cell of the crafting table grid.
    Grid(usize),
    /// Private storage attached to the player, independent of the chest block.
    Ender(usize),
    /// A slot of the shared container.
    Shared(usize),
    /// The crafting result.
    Result,
    /// A furnace output slot (take only).
    Output(usize),
}

fn layout(menu: Option<&OpenMenu>) -> Vec<Slot> {
    let player_part = (9..36).chain(36..45).map(Slot::Inv);
    match menu.map(|m| m.kind) {
        None => (0..46)
            .map(|i| if i == 0 { Slot::Result } else { Slot::Inv(i) })
            .collect(),
        Some(MenuKind::Crafting) => std::iter::once(Slot::Result)
            .chain((0..9).map(Slot::Grid))
            .chain(player_part)
            .collect(),
        Some(MenuKind::EnderChest) => (0..27).map(Slot::Ender).chain(player_part).collect(),
        Some(MenuKind::Hopper) => (0..5).map(Slot::Shared).chain(player_part).collect(),
        Some(MenuKind::ShulkerBox) => (0..27).map(Slot::Shared).chain(player_part).collect(),
        Some(MenuKind::Chest(rows)) => (0..usize::from(rows) * 9)
            .map(Slot::Shared)
            .chain(player_part)
            .collect(),
        Some(MenuKind::Furnace(_)) => [Slot::Shared(0), Slot::Shared(1), Slot::Output(2)]
            .into_iter()
            .chain(player_part)
            .collect(),
    }
}

fn to_stack(s: Option<Stack>) -> ItemStack {
    s.map_or(ItemStack::EMPTY, |(item, count)| item.stack(count))
}

/// Which inventory armor slot (5 to 8) an item may go into.
fn armor_slot(item: Item) -> Option<usize> {
    use vanadite_data::gameplay::EquipSlot;
    let name = item_name(item)?;
    if name.ends_with("_head") || name.ends_with("_skull") || name == "minecraft:carved_pumpkin" {
        return Some(5);
    }
    match vanadite_data::gameplay::item(name)?.equip_slot? {
        EquipSlot::Head => Some(5),
        EquipSlot::Chest => Some(6),
        EquipSlot::Legs => Some(7),
        EquipSlot::Feet => Some(8),
        _ => None,
    }
}

/// A view of the open window over the player's inventory and the shared container.
struct Window<'a> {
    player: &'a mut Player,
    shared: Option<&'a mut Container>,
    /// The second half of a double chest (its slots follow the first half's 27).
    second: Option<&'a mut Container>,
    slots: Vec<Slot>,
}

impl Window<'_> {
    fn grid(&self) -> (Vec<Option<Stack>>, usize) {
        match &self.player.menu {
            Some(m) if m.kind == MenuKind::Crafting => (m.grid.clone(), 3),
            _ => (self.player.inventory[1..5].to_vec(), 2),
        }
    }

    fn get(&self, slot: Slot) -> Option<Stack> {
        match slot {
            Slot::Inv(i) => self.player.inventory[i],
            Slot::Ender(i) => self.player.ender_chest[i],
            Slot::Grid(i) => self.player.menu.as_ref().and_then(|m| m.grid[i]),
            Slot::Shared(i) if i >= 27 && self.second.is_some() => self
                .second
                .as_ref()
                .and_then(|c| c.slots.get(i - 27).copied().flatten()),
            Slot::Shared(i) | Slot::Output(i) => self
                .shared
                .as_ref()
                .and_then(|c| c.slots.get(i).copied().flatten()),
            Slot::Result => {
                let (grid, size) = self.grid();
                craft(&grid, size)
            }
        }
    }

    fn set(&mut self, slot: Slot, value: Option<Stack>) {
        let value = value.filter(|(_, n)| *n > 0);
        match slot {
            Slot::Inv(i) => {
                self.player.inventory[i] = value;
                self.player.look.equipment_dirty = true;
            }
            Slot::Ender(i) => self.player.ender_chest[i] = value,
            Slot::Grid(i) => {
                if let Some(m) = &mut self.player.menu {
                    m.grid[i] = value;
                }
            }
            Slot::Shared(i) if i >= 27 && self.second.is_some() => {
                if let Some(c) = &mut self.second
                    && let Some(s) = c.slots.get_mut(i - 27)
                {
                    *s = value;
                }
            }
            Slot::Shared(i) | Slot::Output(i) => {
                if let Some(c) = &mut self.shared
                    && let Some(s) = c.slots.get_mut(i)
                {
                    if i == 0
                        && matches!(
                            self.player.menu.as_ref().map(|m| m.kind),
                            Some(MenuKind::Furnace(_))
                        )
                        && s.map(|x| x.0) != value.map(|x| x.0)
                    {
                        c.furnace[2] = 0;
                    }
                    *s = value;
                }
            }
            Slot::Result => {}
        }
    }

    /// Whether `item` may be put into `slot` by a player.
    fn accepts(&self, slot: Slot, item: Item) -> bool {
        match slot {
            Slot::Result | Slot::Output(_) => false,
            Slot::Shared(i) if i >= 27 => {
                self.second.as_ref().is_some_and(|c| i - 27 < c.slots.len())
            }
            Slot::Shared(i) => {
                if self.shared.as_ref().is_none_or(|c| i >= c.slots.len()) {
                    return false;
                }
                match self.player.menu.as_ref().map(|m| m.kind) {
                    Some(MenuKind::ShulkerBox) => {
                        !item_name(item).is_some_and(|name| name.ends_with("shulker_box"))
                    }
                    Some(MenuKind::Furnace(_)) if i == 1 => {
                        super::crafting::fuel_ticks(item).is_some()
                            || item_name(item) == Some("minecraft:bucket")
                    }
                    _ => true,
                }
            }
            Slot::Inv(i @ 5..=8) => armor_slot(item) == Some(i),
            _ => true,
        }
    }

    fn limit(&self, slot: Slot, item: Item) -> i32 {
        if matches!(slot, Slot::Inv(5..=8))
            || (matches!(slot, Slot::Shared(1))
                && matches!(
                    self.player.menu.as_ref().map(|m| m.kind),
                    Some(MenuKind::Furnace(_))
                )
                && item_name(item) == Some("minecraft:bucket"))
        {
            1
        } else {
            max_stack(item)
        }
    }

    fn may_take(&self, slot: Slot) -> bool {
        !matches!(slot, Slot::Inv(5..=8))
            || self.player.game_mode == GameMode::Creative
            || self
                .get(slot)
                .is_none_or(|(item, _)| item.level("minecraft:binding_curse") == 0)
    }

    /// Uses up one of each ingredient after the result was taken.
    fn consume_grid(&mut self) {
        let cells: Vec<Slot> = match &self.player.menu {
            Some(m) if m.kind == MenuKind::Crafting => (0..9).map(Slot::Grid).collect(),
            _ => (1..5).map(Slot::Inv).collect(),
        };
        for cell in cells {
            if let Some((item, count)) = self.get(cell) {
                self.set(cell, Some((item, count - 1)));
                if let Some(rest) = crafting_remainder(item) {
                    if count == 1 {
                        self.set(cell, Some((rest, 1)));
                    } else if insert_stack(&mut self.player.inventory[9..45], rest, 1) != 0 {
                        self.player.pending_drops.push((rest, 1));
                    }
                }
            }
        }
    }

    /// Merges a stack into `targets` (first onto equal items, then into empty slots); returns
    /// what did not fit.
    fn move_into(&mut self, (item, mut count): Stack, targets: &[Slot]) -> i32 {
        for pass in 0..2 {
            for &t in targets {
                if count == 0 {
                    return 0;
                }
                if !self.accepts(t, item) {
                    continue;
                }
                let max = self.limit(t, item);
                match self.get(t) {
                    Some((other, n)) if pass == 0 && other == item && n < max => {
                        let add = count.min(max - n);
                        self.set(t, Some((item, n + add)));
                        count -= add;
                    }
                    None if pass == 1 => {
                        let add = count.min(max);
                        self.set(t, Some((item, add)));
                        count -= add;
                    }
                    _ => {}
                }
            }
        }
        count
    }

    fn player_slots(&self) -> (Vec<Slot>, Vec<Slot>) {
        let main = (9..36).map(Slot::Inv).collect();
        let hotbar = (36..45).map(Slot::Inv).collect();
        (main, hotbar)
    }

    /// Shift-click.
    fn quick_move(&mut self, index: usize) {
        let Some(&slot) = self.slots.get(index) else {
            return;
        };
        let (main, hotbar) = self.player_slots();
        let inventory_back: Vec<Slot> = hotbar
            .iter()
            .rev()
            .chain(main.iter().rev())
            .copied()
            .collect();
        if slot == Slot::Result {
            // Craft as many as fit.
            for _ in 0..64 {
                let Some(result) = self.get(Slot::Result) else {
                    break;
                };
                let snapshot = self.player.inventory;
                if self.move_into(result, &inventory_back) > 0 {
                    self.player.inventory = snapshot;
                    break;
                }
                self.consume_grid();
            }
            return;
        }
        let Some(stack) = self.get(slot) else {
            return;
        };
        let targets: Vec<Slot> = match slot {
            Slot::Inv(i) if (9..45).contains(&i) => {
                let container: Vec<Slot> = self
                    .slots
                    .iter()
                    .copied()
                    .filter(|s| matches!(s, Slot::Shared(_) | Slot::Ender(_)))
                    .collect();
                let furnace = matches!(
                    self.player.menu.as_ref().map(|m| m.kind),
                    Some(MenuKind::Furnace(_))
                );
                if furnace {
                    let kind = match self.player.menu.as_ref().map(|m| m.kind) {
                        Some(MenuKind::Furnace(k)) => k,
                        _ => "minecraft:smelting",
                    };
                    if super::crafting::cooking(kind, stack.0).is_some() {
                        vec![Slot::Shared(0)]
                    } else if super::crafting::fuel_ticks(stack.0).is_some() {
                        vec![Slot::Shared(1)]
                    } else if i < 36 {
                        hotbar.clone()
                    } else {
                        main.clone()
                    }
                } else if !container.is_empty() {
                    container
                } else if self.player.menu.is_none()
                    && let Some(a) =
                        armor_slot(stack.0).filter(|&a| self.player.inventory[a].is_none())
                {
                    vec![Slot::Inv(a)]
                } else if i < 36 {
                    hotbar.clone()
                } else {
                    main.clone()
                }
            }
            Slot::Shared(_) | Slot::Ender(_) | Slot::Output(_) => inventory_back,
            // From the grid or armour into the inventory.
            _ => main.iter().chain(hotbar.iter()).copied().collect(),
        };
        let left = self.move_into(stack, &targets);
        self.set(slot, Some((stack.0, left)));
    }
}

impl Game {
    fn menu_still_valid(&self, pi: usize) -> bool {
        let player = &self.players[pi];
        let Some(m) = &player.menu else {
            return true;
        };
        let dx = f64::from(m.pos.x) + 0.5 - player.pos.0;
        let dy = f64::from(m.pos.y) + 0.5 - player.pos.1;
        let dz = f64::from(m.pos.z) + 0.5 - player.pos.2;
        if dx * dx + dy * dy + dz * dz > 64.0 || player.is_dead() {
            return false;
        }
        let Some(state) = self.world.block(m.pos) else {
            return false;
        };
        state.block().name == m.block
            && double_chest_partner(&*self.world, m.pos, state) == m.second
            && (!m.kind.shared()
                || (self.containers.contains_key(&m.pos)
                    && m.second
                        .is_none_or(|pos| self.containers.contains_key(&pos))))
    }

    fn force_close_menu(&mut self, pi: usize) {
        if let Some(id) = self.players[pi].menu.as_ref().map(|m| m.id) {
            self.close_menu(pi);
            self.players[pi].send(&p::ClientboundContainerClose {
                container_id: VarInt(i32::from(id)),
            });
            self.send_window(pi);
        }
    }

    pub(super) fn validate_open_menus(&mut self) {
        for pi in 0..self.players.len() {
            if !self.menu_still_valid(pi) {
                self.force_close_menu(pi);
            }
        }
        if self.level.game_time % 20 == 0 {
            self.containers
                .retain(|pos, _| self.world.loaded_chunk(pos.chunk()).is_some());
        }
    }

    fn may_change_menu(&mut self, pi: usize, id: i32) -> bool {
        if !self.menu_still_valid(pi) {
            self.force_close_menu(pi);
            return false;
        }
        let p = &self.players[pi];
        if p.menu.as_ref().map_or(0, |m| i32::from(m.id)) != id
            || p.is_dead()
            || p.game_mode == GameMode::Spectator
        {
            self.send_window(pi);
            return false;
        }
        true
    }

    /// Recipe-book display ids refer to the index in the sorted generated recipe list.
    pub(super) fn place_recipe(
        &mut self,
        entity_id: i32,
        container_id: i32,
        recipe_id: i32,
        max_items: bool,
    ) -> bool {
        let Some(pi) = self.players.iter().position(|p| p.entity_id == entity_id) else {
            return false;
        };
        if !self.may_change_menu(pi, container_id) {
            return false;
        }
        let mut w = Self::window(&mut self.players, &mut self.containers, pi);
        w.player.drag = None;
        let (slots, size, furnace) = match w.player.menu.as_ref().map(|m| m.kind) {
            None => ((1..5).map(Slot::Inv).collect::<Vec<_>>(), 2, None),
            Some(MenuKind::Crafting) => ((0..9).map(Slot::Grid).collect(), 3, None),
            Some(MenuKind::Furnace(kind)) => (vec![Slot::Shared(0)], 1, Some(kind)),
            _ => return false,
        };
        let grid = slots.iter().map(|&s| w.get(s)).collect::<Vec<_>>();
        let new_grid = super::crafting::place_recipe(
            recipe_id as usize,
            furnace,
            size,
            &grid,
            &mut w.player.inventory[9..45],
            max_items,
        );
        let ok = new_grid.is_some();
        if let Some(new_grid) = new_grid {
            for (slot, value) in slots.into_iter().zip(new_grid) {
                w.set(slot, value);
            }
            w.player.look.equipment_dirty = true;
            if let Some(m) = w.player.menu.as_ref().filter(|m| m.kind.shared()) {
                let pos = m.pos;
                self.store_container(pos);
                self.update_viewers_of_open_container(pi);
            }
        }
        self.send_window(pi);
        ok
    }

    fn window<'a>(
        players: &'a mut [Player],
        containers: &'a mut HashMap<BlockPos, Container>,
        pi: usize,
    ) -> Window<'a> {
        let player = &mut players[pi];
        let (shared, second) = match &player.menu {
            Some(m) if m.kind.shared() => match m.second {
                Some(other) => {
                    let [a, b] = containers.get_disjoint_mut([&m.pos, &other]);
                    (a, b)
                }
                None => (containers.get_mut(&m.pos), None),
            },
            _ => (None, None),
        };
        let slots = layout(player.menu.as_ref());
        Window {
            player,
            shared,
            second,
            slots,
        }
    }

    /// Applies a click and resends the window.
    pub(super) fn container_click(&mut self, entity_id: i32, c: &p::ContainerClick) {
        let Some(pi) = self.players.iter().position(|p| p.entity_id == entity_id) else {
            return;
        };
        if !self.may_change_menu(pi, c.container_id.0) {
            return;
        }
        let creative = self.players[pi].game_mode == GameMode::Creative;
        let mut thrown: Vec<Stack> = Vec::new();
        {
            let mut w = Self::window(&mut self.players, &mut self.containers, pi);
            let old_output = w
                .shared
                .as_ref()
                .and_then(|c| c.slots.get(2).copied().flatten());
            if c.mode.0 != click::QUICK_CRAFT {
                w.player.drag = None;
            }
            let index = usize::try_from(c.slot)
                .ok()
                .filter(|&i| i < w.slots.len() && w.may_take(w.slots[i]));
            let button = c.button;
            match c.mode.0 {
                click::PICKUP if button <= 1 => match index {
                    None if c.slot == -999 => {
                        if let Some((item, count)) = w.player.cursor {
                            let n = if button == 0 { count } else { 1 };
                            thrown.push((item, n));
                            w.player.cursor = (count > n).then_some((item, count - n));
                        }
                    }
                    Some(i) => pickup(&mut w, i, button),
                    None => {}
                },
                click::QUICK_MOVE => {
                    if let Some(i) = index {
                        w.quick_move(i);
                    }
                }
                click::SWAP => {
                    let other = match button {
                        0..=8 => Some(Slot::Inv(36 + usize::from(button))),
                        40 => Some(Slot::Inv(45)),
                        _ => None,
                    };
                    if let (Some(i), Some(other)) = (index, other) {
                        let slot = w.slots[i];
                        let a = w.get(slot);
                        let b = w.get(other);
                        if slot == Slot::Result {
                            if b.is_none()
                                && let Some(result) = a
                            {
                                w.set(other, Some(result));
                                w.consume_grid();
                            }
                        } else if b.is_none_or(|(item, count)| {
                            w.accepts(slot, item) && count <= w.limit(slot, item)
                        }) && a.is_none_or(|(item, _)| w.accepts(other, item))
                        {
                            w.set(slot, b);
                            w.set(other, a);
                        }
                    }
                }
                click::CLONE => {
                    if creative
                        && w.player.cursor.is_none()
                        && let Some(i) = index
                        && let Some((item, _)) = w.get(w.slots[i])
                    {
                        w.player.cursor = Some((item, max_stack(item)));
                    }
                }
                click::THROW if button <= 1 => {
                    if w.player.cursor.is_none()
                        && let Some(i) = index
                    {
                        let slot = w.slots[i];
                        if let Some((item, count)) = w.get(slot) {
                            if slot == Slot::Result {
                                thrown.push((item, count));
                                w.consume_grid();
                            } else {
                                let n = if button == 1 { count } else { 1 };
                                thrown.push((item, n));
                                w.set(slot, Some((item, count - n)));
                            }
                        }
                    }
                }
                click::QUICK_CRAFT => quick_craft(&mut w, index, button, creative),
                click::PICKUP_ALL => {
                    if let (Some((item, mut count)), Some(_)) = (w.player.cursor, index) {
                        let max = max_stack(item);
                        let slots = w.slots.clone();
                        for pass in 0..2 {
                            for &s in &slots {
                                if count >= max || matches!(s, Slot::Result) || !w.may_take(s) {
                                    continue;
                                }
                                if let Some((other, n)) = w.get(s)
                                    && other == item
                                    && (pass == 1 || n < max)
                                {
                                    let take = n.min(max - count);
                                    count += take;
                                    w.set(s, Some((item, n - take)));
                                }
                            }
                        }
                        w.player.cursor = Some((item, count));
                    }
                }
                _ => {}
            }
            if let Some(container) = w.shared.as_mut()
                && container.experience > 0
                && old_output != container.slots[2]
            {
                let xp = container.take_experience(&mut self.rng);
                if xp > 0 {
                    w.player.add_experience(xp);
                }
            }
        }
        for (item, count) in thrown {
            self.throw_item(pi, item, count);
        }
        if let Some(pos) = self.players[pi]
            .menu
            .as_ref()
            .filter(|m| m.kind.shared())
            .map(|m| m.pos)
        {
            self.store_container(pos);
            if let Some(other) = self.players[pi].menu.as_ref().and_then(|m| m.second) {
                self.store_container(other);
            }
        }
        self.send_window(pi);
        self.update_viewers_of_open_container(pi);
    }

    /// Sends the full content of the player's open window.
    pub(super) fn send_window(&mut self, pi: usize) {
        let items: Vec<ItemStack> = {
            let w = Self::window(&mut self.players, &mut self.containers, pi);
            w.slots.iter().map(|&s| to_stack(w.get(s))).collect()
        };
        let player = &mut self.players[pi];
        player.state_id = player.state_id.wrapping_add(1) & 0x7fff;
        let id = player.menu.as_ref().map_or(0, |m| i32::from(m.id));
        player.send(&p::ContainerSetContent {
            container_id: VarInt(id),
            state_id: VarInt(player.state_id),
            items,
            carried: to_stack(player.cursor),
        });
    }

    /// Refreshes other players looking into the same container.
    fn update_viewers_of_open_container(&mut self, pi: usize) {
        let Some(pos) = self.players[pi]
            .menu
            .as_ref()
            .filter(|m| m.kind.shared())
            .map(|m| (m.pos, m.second))
        else {
            return;
        };
        let others: Vec<usize> = (0..self.players.len())
            .filter(|&i| {
                i != pi
                    && self.players[i].menu.as_ref().is_some_and(|m| {
                        m.pos == pos.0 || m.second == Some(pos.0) || pos.1 == Some(m.pos)
                    })
            })
            .collect();
        for i in others {
            self.send_window(i);
        }
    }

    /// Opens a window for a block a player clicked.
    pub(super) fn open_menu(&mut self, entity_id: i32, kind: &str, pos: BlockPos) {
        let Some(pi) = self.players.iter().position(|p| p.entity_id == entity_id) else {
            return;
        };
        let Some(chunk) = self.world.loaded_chunk(pos.chunk()) else {
            return;
        };
        let mut chunks = vec![chunk];
        let Some(state) = self.world.block(pos) else {
            return;
        };
        if self.players[pi].is_dead()
            || self.players[pi].game_mode == GameMode::Spectator
            || !matches!(super::blocks::interact(&*self.world, pos, state),
                super::blocks::Interaction::Open(actual) if actual == kind)
        {
            return;
        }
        let block = state.block().name;
        let (kind, menu_type, title) = match kind {
            "hopper" => (MenuKind::Hopper, "minecraft:hopper", "container.hopper"),
            "crafting" => (
                MenuKind::Crafting,
                "minecraft:crafting",
                "container.crafting",
            ),
            "ender_chest" => (
                MenuKind::EnderChest,
                "minecraft:generic_9x3",
                "container.enderchest",
            ),
            "chest" if block.ends_with("shulker_box") => (
                MenuKind::ShulkerBox,
                "minecraft:shulker_box",
                "container.shulkerBox",
            ),
            "chest" if double_chest_partner(&*self.world, pos, state).is_some() => (
                MenuKind::Chest(6),
                "minecraft:generic_9x6",
                "container.chestDouble",
            ),
            "chest" => {
                let title = match block {
                    "minecraft:barrel" => "container.barrel",
                    _ => "container.chest",
                };
                (MenuKind::Chest(3), "minecraft:generic_9x3", title)
            }
            "furnace" => match block {
                "minecraft:blast_furnace" => (
                    MenuKind::Furnace("minecraft:blasting"),
                    "minecraft:blast_furnace",
                    "container.blast_furnace",
                ),
                "minecraft:smoker" => (
                    MenuKind::Furnace("minecraft:smoking"),
                    "minecraft:smoker",
                    "container.smoker",
                ),
                _ => (
                    MenuKind::Furnace("minecraft:smelting"),
                    "minecraft:furnace",
                    "container.furnace",
                ),
            },
            _ => return,
        };
        let size = match kind {
            MenuKind::Chest(rows) => usize::from(rows) * 9,
            MenuKind::Furnace(_) => 3,
            MenuKind::ShulkerBox => 27,
            MenuKind::Hopper => 5,
            MenuKind::Crafting | MenuKind::EnderChest => 0,
        };
        // A double chest shows the "right" half first.
        let (pos, second) = match double_chest_partner(&*self.world, pos, state) {
            Some(other) if state.get("type") == Some("right") => (pos, Some(other)),
            Some(other) => (other, Some(pos)),
            None => (pos, None),
        };
        for p in std::iter::once(pos).chain(second) {
            if p.chunk() != chunks[0].read().pos {
                let Some(entry) = self.world.loaded_chunk(p.chunk()) else {
                    return;
                };
                chunks.push(entry);
            }
            if matches!(
                block,
                "minecraft:chest" | "minecraft:trapped_chest" | "minecraft:ender_chest"
            ) && self
                .world
                .block(BlockPos::new(p.x, p.y + 1, p.z))
                .is_some_and(|s| s.occludes() && s.is_full_cube())
            {
                return;
            }
        }
        if size > 0 {
            self.load_container(pos, size.min(27));
        }
        if let Some(other) = second {
            self.load_container(other, 27);
        }
        self.close_menu(pi);
        let player = &mut self.players[pi];
        let id = player.next_menu_id();
        player.menu = Some(OpenMenu {
            id,
            kind,
            pos,
            grid: if kind == MenuKind::Crafting {
                vec![None; 9]
            } else {
                Vec::new()
            },
            second,
            _chunks: chunks,
            block,
        });
        let Some(menu_type) = vanadite_data::static_registry_id("minecraft:menu", menu_type) else {
            player.menu = None;
            return;
        };
        player.send(&p::OpenScreen {
            container_id: VarInt(i32::from(id)),
            menu_type: VarInt(menu_type as i32),
            title: (&Text::translated(title)).into(),
        });
        self.send_window(pi);
        if let MenuKind::Furnace(_) = kind {
            self.send_furnace_data(pi);
        }
    }

    /// Closes the player's open window (the inventory if none): items in crafting grids and
    /// on the cursor go back into the inventory or are dropped.
    pub(super) fn close_menu(&mut self, pi: usize) {
        let player = &mut self.players[pi];
        let mut back: Vec<Stack> = Vec::new();
        if let Some(m) = player.menu.take() {
            back.extend(m.grid.into_iter().flatten());
        }
        for cell in &mut player.inventory[1..5] {
            back.extend(cell.take());
        }
        back.extend(player.cursor.take());
        player.drag = None;
        let mut overflow = Vec::new();
        for (item, count) in back {
            let left = self.players[pi].give(item, count, max_stack(item));
            if left > 0 {
                overflow.push((item, left));
            }
        }
        for (item, count) in overflow {
            self.throw_item(pi, item, count);
        }
    }

    /// A container window closed by the client.
    pub(super) fn menu_closed(&mut self, entity_id: i32, container_id: i32) {
        if let Some(pi) = self.players.iter().position(|p| p.entity_id == entity_id)
            && self.players[pi]
                .menu
                .as_ref()
                .map_or(0, |m| i32::from(m.id))
                == container_id
        {
            self.close_menu(pi);
            self.send_window(pi);
        }
    }
}

/// A plain left (button 0) or right (button 1) click on a slot.
fn pickup(w: &mut Window<'_>, index: usize, button: u8) {
    let slot = w.slots[index];
    let current = w.get(slot);
    let cursor = w.player.cursor;
    if slot == Slot::Result {
        if let Some((item, count)) = current {
            match cursor {
                None => w.player.cursor = Some((item, count)),
                Some((c, n)) if c == item && n + count <= max_stack(item) => {
                    w.player.cursor = Some((item, n + count));
                }
                _ => return,
            }
            w.consume_grid();
        }
        return;
    }
    match (cursor, current) {
        (None, None) => {}
        (None, Some((item, count))) => {
            let take = if button == 0 { count } else { (count + 1) / 2 };
            w.player.cursor = Some((item, take));
            w.set(slot, Some((item, count - take)));
        }
        (Some((item, count)), None) => {
            if w.accepts(slot, item) {
                let put = if button == 0 { count } else { 1 }.min(w.limit(slot, item));
                w.set(slot, Some((item, put)));
                w.player.cursor = (count > put).then_some((item, count - put));
            }
        }
        (Some((item, count)), Some((other, n))) => {
            if item == other {
                if !w.accepts(slot, item) {
                    // Take from output slots onto the cursor.
                    let add = n.min((max_stack(item) - count).max(0));
                    w.player.cursor = Some((item, count + add));
                    w.set(slot, Some((item, n - add)));
                    return;
                }
                let put = if button == 0 { count } else { 1 }.min((w.limit(slot, item) - n).max(0));
                w.set(slot, Some((item, n + put)));
                w.player.cursor = (count > put).then_some((item, count - put));
            } else if w.accepts(slot, item) && count <= w.limit(slot, item) {
                w.set(slot, Some((item, count)));
                w.player.cursor = Some((other, n));
            }
        }
    }
}

/// Dragging items over slots: stage 0 starts, 1 adds a slot, 2 ends and distributes.
fn quick_craft(w: &mut Window<'_>, index: Option<usize>, button: u8, creative: bool) {
    let stage = button & 3;
    let kind = (button >> 2) & 3;
    if button > 10
        || stage == 3
        || (kind == 2 && !creative)
        || w.player.cursor.is_none()
        || (stage != 0 && w.player.drag.as_ref().is_none_or(|d| d.0 != kind))
    {
        w.player.drag = None;
        return;
    }
    match stage {
        0 => w.player.drag = Some((kind, Vec::new())),
        1 => {
            if let (Some((_, slots)), Some(i)) = (&mut w.player.drag, index)
                && !slots.contains(&i)
            {
                slots.push(i);
            }
        }
        _ => {
            let Some((kind, slots)) = w.player.drag.take() else {
                return;
            };
            let Some((item, mut count)) = w.player.cursor else {
                return;
            };
            let targets: Vec<Slot> = slots
                .iter()
                .filter_map(|&i| w.slots.get(i).copied())
                .filter(|&s| {
                    w.accepts(s, item)
                        && w.get(s)
                            .is_none_or(|(o, n)| o == item && n < w.limit(s, item))
                })
                .collect();
            if targets.is_empty() {
                return;
            }
            let max = max_stack(item);
            let each = match kind {
                0 => (count / targets.len() as i32).max(1),
                1 => 1,
                _ => max,
            };
            for s in targets {
                let max = w.limit(s, item);
                if count == 0 && kind != 2 {
                    break;
                }
                let have = w.get(s).map_or(0, |(_, n)| n);
                let add = if kind == 2 {
                    max - have
                } else {
                    each.min(count).min(max - have)
                };
                if add > 0 {
                    w.set(s, Some((item, have + add)));
                    if kind != 2 {
                        count -= add;
                    }
                }
            }
            w.player.cursor = (count > 0).then_some((item, count));
        }
    }
}

impl Game {
    /// Sends a furnace's fire and progress bars to a player who has it open.
    pub(super) fn send_furnace_data(&mut self, pi: usize) {
        let Some((id, pos)) = self.players[pi]
            .menu
            .as_ref()
            .filter(|m| matches!(m.kind, MenuKind::Furnace(_)))
            .map(|m| (m.id, m.pos))
        else {
            return;
        };
        let values = self.containers.get(&pos).map_or([0; 4], |c| c.furnace);
        for (property, value) in values.into_iter().enumerate() {
            self.players[pi].send(&p::ContainerSetData {
                container_id: VarInt(i32::from(id)),
                property: property as i16,
                value: value.min(i16::MAX as u32) as i16,
            });
        }
    }
}

impl Game {
    /// When a container or workstation block is gone: drops its contents and closes the
    /// windows players have open on it.
    pub(super) fn block_entity_removed(&mut self, pos: BlockPos) {
        let still_there = self.world.block(pos).is_some_and(|s| {
            matches!(
                super::blocks::interact(&*self.world, pos, s),
                super::blocks::Interaction::Open(_)
            )
        });
        if still_there {
            if self
                .world
                .block(pos)
                .is_some_and(|s| s.block().name == "minecraft:hopper")
                && !self.containers.contains_key(&pos)
            {
                self.load_container(pos, 5);
                self.store_container(pos);
            }
            return;
        }
        let saved = self
            .world
            .block_entity(pos)
            .map(|e| Container::from_entity(&e, 54));
        if let Some(mut container) = self.containers.remove(&pos).or(saved) {
            let xp = container.take_experience(&mut self.rng);
            if xp > 0 {
                self.spawn_experience(
                    (
                        f64::from(pos.x) + 0.5,
                        f64::from(pos.y) + 0.5,
                        f64::from(pos.z) + 0.5,
                    ),
                    xp,
                );
            }
            for (item, count) in container.slots.into_iter().flatten() {
                self.drop_at_block(pos, item, count);
            }
        }
        self.world.set_block_entity(pos, None);
        let viewers: Vec<usize> = (0..self.players.len())
            .filter(|&i| {
                self.players[i]
                    .menu
                    .as_ref()
                    .is_some_and(|m| m.pos == pos || m.second == Some(pos))
            })
            .collect();
        for pi in viewers {
            self.force_close_menu(pi);
        }
    }
}

/// Block entity type stored for a container block.
fn entity_kind(block: &str) -> &'static str {
    match block {
        "minecraft:trapped_chest" => "minecraft:trapped_chest",
        "minecraft:barrel" => "minecraft:barrel",
        "minecraft:hopper" => "minecraft:hopper",
        "minecraft:furnace" => "minecraft:furnace",
        "minecraft:blast_furnace" => "minecraft:blast_furnace",
        "minecraft:smoker" => "minecraft:smoker",
        b if b.ends_with("shulker_box") => "minecraft:shulker_box",
        _ => "minecraft:chest",
    }
}

impl Container {
    fn advance_furnace(&mut self, kind: &str) {
        self.furnace[0] = self.furnace[0].saturating_sub(1);
        let recipe = self.slots[0].and_then(|(item, _)| super::crafting::cooking(kind, item));
        let Some(((out, count), time, xp)) = recipe.filter(|((item, n), _, _)| {
            self.slots[2].is_none_or(|(other, have)| *item == other && n + have <= max_stack(other))
        }) else {
            self.furnace[2] = 0;
            return;
        };
        // 26.4 records base cooking ticks for all three recipe kinds.
        let speed = if kind == "minecraft:smelting" { 1 } else { 2 };
        let time = time.div_ceil(speed);
        self.furnace[3] = time;
        if self.furnace[0] == 0 {
            let fuel = self.slots[1].and_then(|(item, n)| {
                super::crafting::fuel_ticks(item).map(|ticks| (item, n, ticks))
            });
            let Some((fuel, n, ticks)) = fuel else {
                self.furnace[2] = self.furnace[2].saturating_sub(2);
                return;
            };
            // Smokers and blast furnaces cook twice as quickly for the same fuel cost.
            let ticks = ticks / speed;
            self.furnace[0] = ticks;
            self.furnace[1] = ticks;
            self.slots[1] = if n > 1 {
                Some((fuel, n - 1))
            } else {
                crafting_remainder(fuel).map(|item| (item, 1))
            };
        }
        self.furnace[2] += 1;
        if self.furnace[2] < time {
            return;
        }
        self.furnace[2] = 0;
        if let Some((item, n)) = self.slots[0] {
            if item_name(item) == Some("minecraft:wet_sponge")
                && self.slots[1]
                    .is_some_and(|(fuel, _)| item_name(fuel) == Some("minecraft:bucket"))
            {
                self.slots[1] =
                    super::player::item_id("minecraft:water_bucket").map(|bucket| (bucket, 1));
            }
            self.slots[0] = (n > 1).then_some((item, n - 1));
        }
        self.slots[2] = Some((out, self.slots[2].map_or(0, |s| s.1) + count));
        self.experience = self.experience.saturating_add((xp * 1000.0).round() as u32);
    }

    fn take_experience(&mut self, rng: &mut super::loot::Rng) -> u32 {
        let value = std::mem::take(&mut self.experience);
        let remainder = value % 1000;
        value / 1000 + u32::from(remainder != 0 && rng.next_f32() < remainder as f32 / 1000.0)
    }

    fn from_entity(e: &vanadite_world::BlockEntity, size: usize) -> Self {
        let mut slots = vec![None; size];
        for (slot, name, count) in &e.items {
            if let (Some(s), Some(id)) = (
                slots.get_mut(usize::from(*slot)),
                Item::from_saved_name(name),
            ) {
                *s = Some((id, i32::from(*count)));
            }
        }
        let mut furnace = [0; 4];
        for (f, v) in furnace.iter_mut().zip(&e.ints) {
            *f = u32::try_from(*v).unwrap_or(0);
        }
        let experience = e.ints.get(4).copied().unwrap_or(0).max(0) as u32;
        Self {
            slots,
            furnace,
            experience,
            cooldown: if e.kind == "minecraft:hopper" {
                e.ints.first().copied().unwrap_or_default().clamp(0, 8) as u8
            } else {
                0
            },
        }
    }

    fn to_entity(&self, kind: &str) -> vanadite_world::BlockEntity {
        vanadite_world::BlockEntity {
            kind: kind.to_string(),
            items: self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| {
                    let (item, count) = (*s)?;
                    Some((i as u8, item.saved_name()?, count.clamp(1, 255) as u8))
                })
                .collect(),
            ints: if kind == "minecraft:hopper" {
                vec![i32::from(self.cooldown)]
            } else if kind.ends_with("furnace") || kind == "minecraft:smoker" {
                self.furnace
                    .iter()
                    .map(|&v| v as i32)
                    .chain(std::iter::once(self.experience.min(i32::MAX as u32) as i32))
                    .collect()
            } else {
                Vec::new()
            },
        }
    }
}

impl Game {
    /// Makes sure the container at `pos` is in memory (loaded from the world if saved).
    pub(super) fn load_container(&mut self, pos: BlockPos, size: usize) {
        if !self.containers.contains_key(&pos) {
            let c = self
                .world
                .block_entity(pos)
                .map_or_else(Container::default, |e| Container::from_entity(&e, size));
            self.containers.insert(pos, c);
        }
        if let Some(c) = self.containers.get_mut(&pos)
            && c.slots.len() < size
        {
            c.slots.resize(size, None);
        }
    }

    /// Removes the contents of a broken shulker box so they travel with its item instead of
    /// spilling (`copy_components` of the loot table); returns their id, 0 when empty.
    pub(super) fn take_shulker_contents(&mut self, pos: BlockPos) -> u32 {
        let saved = self
            .world
            .block_entity(pos)
            .filter(|e| e.kind == "minecraft:shulker_box")
            .map(|e| Container::from_entity(&e, 27));
        let Some(container) = self.containers.remove(&pos).or(saved) else {
            return 0;
        };
        self.world.set_block_entity(pos, None);
        let slots: Vec<_> = container
            .slots
            .iter()
            .take(27)
            .map(|s| s.map(|(item, count)| item.stack(count)))
            .collect();
        vanadite_packets::play::container_contents::intern(&slots)
    }

    /// Fills a just placed shulker box with the contents its item carried.
    pub(super) fn fill_placed_shulker(&mut self, pos: BlockPos, item: Item) {
        if item.contents == 0 {
            return;
        }
        let slots = vanadite_packets::play::container_contents::get(item.contents);
        let mut container = Container {
            slots: vec![None; 27],
            ..Container::default()
        };
        for (slot, stack) in container.slots.iter_mut().zip(slots.iter()) {
            *slot = stack.and_then(|s| Some((Item::from_stack(s)?, s.count)));
        }
        self.containers.insert(pos, container);
        self.store_container(pos);
    }

    /// Writes a container back into its chunk so it is saved with the world.
    pub(super) fn store_container(&mut self, pos: BlockPos) {
        let Some(c) = self.containers.get(&pos) else {
            return;
        };
        let Some(state) = self.world.block(pos) else {
            return;
        };
        let entity = c.to_entity(entity_kind(state.block().name));
        self.world.set_block_entity(pos, Some(entity));
    }

    /// Advances furnaces: burning fuel and cooking, like vanilla.
    pub(super) fn tick_furnaces(&mut self) {
        let positions: Vec<BlockPos> = self
            .containers
            .iter()
            .filter(|(_, c)| c.slots.len() == 3)
            .map(|(p, _)| *p)
            .collect();
        for pos in positions {
            let Some(_pinned) = self.world.loaded_chunk(pos.chunk()) else {
                // Unloaded: keep it saved, drop it from memory.
                self.containers.remove(&pos);
                continue;
            };
            let Some(state) = self.world.block(pos) else {
                continue;
            };
            let kind = match state.block().name {
                "minecraft:blast_furnace" => "minecraft:blasting",
                "minecraft:smoker" => "minecraft:smoking",
                "minecraft:furnace" => "minecraft:smelting",
                _ => continue,
            };
            let Some(c) = self.containers.get_mut(&pos) else {
                continue;
            };
            let before = c.furnace;
            let slots = [c.slots[0], c.slots[1], c.slots[2]];
            c.advance_furnace(kind);
            let lit = c.furnace[0] > 0;
            let slots_changed = slots != c.slots.as_slice();
            let changed = before != c.furnace || slots_changed;
            if state.get("lit").is_some_and(|l| (l == "true") != lit) {
                let new = state.with("lit", if lit { "true" } else { "false" });
                if self.world.set_block(pos, new).is_some() {
                    self.broadcast_block(pos, new);
                }
            }
            if changed {
                self.store_container(pos);
                let viewers: Vec<usize> = (0..self.players.len())
                    .filter(|&i| {
                        self.players[i]
                            .menu
                            .as_ref()
                            .is_some_and(|m| m.pos == pos || m.second == Some(pos))
                    })
                    .collect();
                for pi in viewers {
                    if slots_changed {
                        self.send_window(pi);
                    }
                    self.send_furnace_data(pi);
                }
            }
        }
    }
}

impl Game {
    /// Resume hoppers and furnaces that still have work in a newly loaded chunk.
    pub(super) fn resume_containers(&mut self, chunk: vanadite_world::ChunkPos) {
        let Some(entry) = self.world.loaded_chunk(chunk) else {
            return;
        };
        let active: Vec<_> = entry
            .read()
            .block_entities
            .iter()
            .filter(|(_, e)| {
                e.kind == "minecraft:hopper"
                    || matches!(
                        e.kind.as_str(),
                        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker"
                    ) && (e.ints.first().is_some_and(|&b| b > 0)
                        || e.items.iter().any(|(s, _, _)| *s == 0))
            })
            .map(|(&(x, y, z), e)| {
                (
                    BlockPos::new(x, y, z),
                    if e.kind == "minecraft:hopper" { 5 } else { 3 },
                )
            })
            .collect();
        for (pos, size) in active {
            self.load_container(pos, size);
        }
    }
}

/// The other half of a double chest at `pos`, if it is one.
fn double_chest_partner(
    world: &dyn super::blocks::Blocks,
    pos: BlockPos,
    state: vanadite_data::BlockState,
) -> Option<BlockPos> {
    use super::blocks::{Dir, step};
    let facing = state.get("facing").and_then(Dir::from_name)?;
    let side = match state.get("type")? {
        "left" => facing.clockwise(),
        "right" => facing.counter_clockwise(),
        _ => return None,
    };
    let other = step(pos, side);
    world
        .get(other)
        .filter(|o| {
            o.block().name == state.block().name
                && o.get("facing") == state.get("facing")
                && matches!(
                    (o.get("type"), state.get("type")),
                    (Some("left"), Some("right")) | (Some("right"), Some("left"))
                )
        })
        .map(|_| other)
}

#[cfg(test)]
mod tests {
    use super::super::player::item_id;
    use super::*;

    fn item(name: &str) -> Item {
        item_id(name).expect(name)
    }

    fn player() -> Player {
        let profile = vanadite_packets::GameProfile {
            id: vanadite_protocol::Uuid::NIL,
            name: "Alice".into(),
            properties: Vec::new(),
        };
        let (sink, _, _) = super::super::io::PlayerSink::new();
        let (_, inbound) = tokio::sync::mpsc::channel(16);
        Player::new(
            1,
            profile,
            sink,
            inbound,
            (0.0, 0.0, 0.0),
            (0.0, 0.0),
            GameMode::Survival,
            4,
            std::time::Instant::now(),
        )
    }

    fn menu(kind: MenuKind) -> OpenMenu {
        OpenMenu {
            id: 1,
            kind,
            pos: BlockPos::default(),
            grid: vec![None; 9],
            second: None,
            _chunks: Vec::new(),
            block: "minecraft:crafting_table",
        }
    }

    #[test]
    fn shift_crafting_checks_space_and_retains_all_bottles() {
        let mut players = [player()];
        let mut containers = HashMap::new();
        let mut w = Game::window(&mut players, &mut containers, 0);
        let honey = Some((item("minecraft:honey_bottle"), 3));
        w.player.inventory[1..5].fill(honey);
        w.player.inventory[9..45].fill(Some((item("minecraft:stone"), 64)));
        w.quick_move(0);
        assert_eq!(w.player.inventory[1..5], [honey; 4]);
        w.player.inventory[44] = None;
        w.quick_move(0);
        assert_eq!(
            w.player.inventory[44],
            Some((item("minecraft:honey_block"), 3))
        );
        let bottle = item("minecraft:glass_bottle");
        assert_eq!(w.player.inventory[1..5], [Some((bottle, 1)); 4]);
        assert_eq!(w.player.pending_drops, vec![(bottle, 1); 8]);
    }

    #[test]
    fn private_and_temporary_slots_survive_saves_without_touching_shared_slots() {
        let mut original = player();
        let pick = Item::from_saved_name("minecraft:iron_pickaxe[damage=35]").expect("tool");
        original.ender_chest[26] = Some((pick, 1));
        original.cursor = Some((item("minecraft:iron_ingot"), 4));
        let mut table = menu(MenuKind::Crafting);
        table.grid[8] = Some((item("minecraft:iron_ingot"), 6));
        original.menu = Some(table);
        original.inventory[9] = Some((item("minecraft:iron_ingot"), 63));
        let mut restored = player();
        assert!(restored.restore_inventory(&original.saved_inventory()));
        restored.return_restored_items();
        assert_eq!(restored.ender_chest, original.ender_chest);
        assert_eq!(
            restored.inventory[9],
            Some((item("minecraft:iron_ingot"), 64))
        );
        assert_eq!(
            restored.inventory[10],
            Some((item("minecraft:iron_ingot"), 9))
        );
        assert!(restored.pending_drops.is_empty());
        assert_eq!(restored.cursor, None);
        let mut chest = Container {
            slots: vec![Some((pick, 1))],
            ..Default::default()
        };
        let entity = chest.to_entity("minecraft:chest");
        chest = Container::from_entity(&entity, 27);
        assert_eq!(chest.slots[0], Some((pick, 1)));
        assert!(chest.slots[1..].iter().all(Option::is_none));
    }

    #[test]
    fn armour_limits_curses_and_drag_validation() {
        let mut players = [player()];
        let mut containers = HashMap::new();
        let mut w = Game::window(&mut players, &mut containers, 0);
        let pumpkin = item("minecraft:carved_pumpkin");
        w.player.cursor = Some((pumpkin, 12));
        pickup(&mut w, 5, 0);
        assert_eq!(w.player.inventory[5], Some((pumpkin, 1)));
        assert_eq!(w.player.cursor, Some((pumpkin, 11)));
        quick_craft(&mut w, None, 0, false);
        quick_craft(&mut w, Some(10), 1, false);
        quick_craft(&mut w, None, 10, false);
        assert_eq!(w.player.inventory[10], None);
        assert_eq!(w.player.cursor, Some((pumpkin, 11)));
        let mut helmet = item("minecraft:iron_helmet");
        helmet
            .enchant("minecraft:binding_curse", 1)
            .expect("binding");
        w.player.inventory[5] = Some((helmet, 1));
        assert!(!w.may_take(Slot::Inv(5)));
        w.player.game_mode = GameMode::Creative;
        assert!(w.may_take(Slot::Inv(5)));
    }

    #[test]
    fn restricted_slots_reject_nesting_invalid_fuel_and_stale_double_chests() {
        let mut players = [player()];
        let mut containers = HashMap::from([(
            BlockPos::default(),
            Container {
                slots: vec![None; 27],
                ..Default::default()
            },
        )]);
        players[0].menu = Some(menu(MenuKind::ShulkerBox));
        let w = Game::window(&mut players, &mut containers, 0);
        assert!(!w.accepts(Slot::Shared(0), item("minecraft:red_shulker_box")));
        assert!(w.accepts(Slot::Shared(0), item("minecraft:chest")));
        assert!(!w.accepts(Slot::Shared(27), item("minecraft:chest")));
        players[0].menu = Some(menu(MenuKind::Furnace("minecraft:smelting")));
        let mut w = Game::window(&mut players, &mut containers, 0);
        assert!(!w.accepts(Slot::Shared(1), item("minecraft:raw_iron")));
        assert!(!w.accepts(Slot::Shared(1), item("minecraft:crimson_planks")));
        assert!(w.accepts(Slot::Shared(1), item("minecraft:oak_planks")));
        let bucket = item("minecraft:bucket");
        w.player.cursor = Some((bucket, 5));
        pickup(&mut w, 1, 0);
        assert_eq!(w.get(Slot::Shared(1)), Some((bucket, 1)));
        assert_eq!(w.player.cursor, Some((bucket, 4)));
        w.set(Slot::Shared(0), Some((item("minecraft:raw_iron"), 2)));
        w.shared.as_mut().expect("furnace").furnace[2] = 196;
        w.set(Slot::Shared(0), Some((item("minecraft:raw_gold"), 1)));
        assert_eq!(w.shared.as_ref().expect("furnace").furnace[2], 0);
    }

    #[test]
    fn blast_furnace_timing_fuel_and_xp_survive_reload_and_only_pay_once() {
        let mut c = Container {
            slots: vec![
                Some((item("minecraft:raw_iron"), 9)),
                Some((item("minecraft:coal"), 1)),
                None,
            ],
            ..Default::default()
        };
        for _ in 0..99 {
            c.advance_furnace("minecraft:blasting");
        }
        assert_eq!(c.slots[2], None);
        assert_eq!(c.furnace[1], 800);
        c.advance_furnace("minecraft:blasting");
        assert_eq!(c.slots[2], Some((item("minecraft:iron_ingot"), 1)));
        let entity = c.to_entity("minecraft:blast_furnace");
        let mut c = Container::from_entity(&entity, 3);
        for _ in 0..710 {
            c.advance_furnace("minecraft:blasting");
        }
        assert_eq!(c.slots[2], Some((item("minecraft:iron_ingot"), 8)));
        assert_eq!(c.slots[0], Some((item("minecraft:raw_iron"), 1)));
        assert_eq!(c.experience, 5600);
        let mut rng = super::super::loot::Rng::new(13);
        assert!(matches!(c.take_experience(&mut rng), 5 | 6));
        assert_eq!(c.take_experience(&mut rng), 0);
    }

    #[test]
    fn wet_sponge_fills_the_lava_fuel_bucket() {
        let mut c = Container {
            slots: vec![
                Some((item("minecraft:wet_sponge"), 1)),
                Some((item("minecraft:lava_bucket"), 1)),
                None,
            ],
            ..Default::default()
        };
        for _ in 0..200 {
            c.advance_furnace("minecraft:smelting");
        }
        assert_eq!(
            c.slots,
            [
                None,
                Some((item("minecraft:water_bucket"), 1)),
                Some((item("minecraft:sponge"), 1))
            ]
        );
    }
}
