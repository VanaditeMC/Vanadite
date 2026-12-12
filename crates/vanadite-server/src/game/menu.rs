//! Container windows: the player inventory with its 2×2 crafting grid, crafting tables, chests
//! and furnaces. Clicks are applied on the game thread with vanilla semantics; the server is
//! authoritative and resends the whole window after every click.

use std::collections::HashMap;

use vanadite_packets::play::{self as p, ItemStack, click};
use vanadite_protocol::VarInt;
use vanadite_protocol::nbt::Text;
use vanadite_world::BlockPos;

use super::Game;
use super::crafting::{Stack, craft, crafting_remainder};
use super::player::{Player, item_name};
use crate::config::GameMode;

/// Kinds of windows besides the inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    Crafting,
    /// A chest-like container with this many rows of nine slots.
    Chest(u8),
    /// A furnace; the recipe type it cooks (`minecraft:smelting`...).
    Furnace(&'static str),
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
}

/// A container block's contents (chests, barrels, furnaces), shared between players.
#[derive(Debug, Clone, Default)]
pub struct Container {
    pub slots: Vec<Option<Stack>>,
    /// Furnace state: remaining burn ticks, burn ticks of the current fuel, cooking progress,
    /// total cooking time.
    pub furnace: [u32; 4],
}

/// Where a window slot's item lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// A slot of the player inventory (menu numbering of the inventory window).
    Inv(usize),
    /// A cell of the crafting table grid.
    Grid(usize),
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

fn max_stack(item: i32) -> i32 {
    vanadite_data::item_max_stack(item)
        .map_or(64, i32::from)
        .max(1)
}

fn to_stack(s: Option<Stack>) -> ItemStack {
    s.map_or(ItemStack::EMPTY, |(item, count)| ItemStack { item, count })
}

/// Which inventory armor slot (5 to 8) an item may go into.
fn armor_slot(item: i32) -> Option<usize> {
    use vanadite_data::gameplay::EquipSlot;
    let name = item_name(item)?;
    if name == "minecraft:elytra" {
        return Some(6);
    }
    match vanadite_data::gameplay::item(name)?.equip_slot? {
        EquipSlot::Head => Some(5),
        EquipSlot::Chest => Some(6),
        EquipSlot::Legs => Some(7),
        EquipSlot::Feet => Some(8),
        _ => None,
    }
    .or_else(|| name.ends_with("_head").then_some(5))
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
                    *s = value;
                }
            }
            Slot::Result => {}
        }
    }

    /// Whether `item` may be put into `slot` by a player.
    fn accepts(&self, slot: Slot, item: i32) -> bool {
        match slot {
            Slot::Result | Slot::Output(_) => false,
            Slot::Shared(i) if i >= 27 && self.second.is_some() => true,
            Slot::Shared(_) => self.shared.is_some(),
            Slot::Inv(i @ 5..=8) => armor_slot(item) == Some(i),
            _ => true,
        }
    }

    /// Uses up one of each ingredient after the result was taken.
    fn consume_grid(&mut self) {
        let cells: Vec<Slot> = match &self.player.menu {
            Some(m) if m.kind == MenuKind::Crafting => (0..9).map(Slot::Grid).collect(),
            _ => (1..5).map(Slot::Inv).collect(),
        };
        for cell in cells {
            if let Some((item, count)) = self.get(cell) {
                if count == 1
                    && let Some(rest) = crafting_remainder(item)
                {
                    self.set(cell, Some((rest, 1)));
                } else {
                    self.set(cell, Some((item, count - 1)));
                }
            }
        }
    }

    /// Merges a stack into `targets` (first onto equal items, then into empty slots); returns
    /// what did not fit.
    fn move_into(&mut self, (item, mut count): Stack, targets: &[Slot]) -> i32 {
        let max = max_stack(item);
        for pass in 0..2 {
            for &t in targets {
                if count == 0 {
                    return 0;
                }
                if !self.accepts(t, item) {
                    continue;
                }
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
                    .filter(|s| matches!(s, Slot::Shared(_)))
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
            // From the container, grid or armour into the inventory.
            _ => main.iter().chain(hotbar.iter()).copied().collect(),
        };
        let left = self.move_into(stack, &targets);
        self.set(slot, Some((stack.0, left)));
    }
}

impl Game {
    fn window<'a>(
        players: &'a mut [Player],
        containers: &'a mut HashMap<BlockPos, Container>,
        pi: usize,
    ) -> Window<'a> {
        let player = &mut players[pi];
        let (shared, second) = match &player.menu {
            Some(m) if matches!(m.kind, MenuKind::Chest(_) | MenuKind::Furnace(_)) => {
                match m.second {
                    Some(other) => {
                        let [a, b] = containers.get_disjoint_mut([&m.pos, &other]);
                        (a, b)
                    }
                    None => (containers.get_mut(&m.pos), None),
                }
            }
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
        let open_id = self.players[pi]
            .menu
            .as_ref()
            .map_or(0, |m| i32::from(m.id));
        if c.container_id.0 != open_id || self.players[pi].game_mode == GameMode::Spectator {
            self.send_window(pi);
            return;
        }
        let creative = self.players[pi].game_mode == GameMode::Creative;
        let mut thrown: Vec<Stack> = Vec::new();
        {
            let mut w = Self::window(&mut self.players, &mut self.containers, pi);
            let index = usize::try_from(c.slot).ok().filter(|&i| i < w.slots.len());
            let button = c.button;
            match c.mode.0 {
                click::PICKUP => match index {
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
                        } else if b.is_none_or(|(item, _)| w.accepts(slot, item))
                            && a.is_none_or(|(item, _)| w.accepts(other, item))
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
                click::THROW => {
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
                                if count >= max || matches!(s, Slot::Result) {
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
        }
        for (item, count) in thrown {
            self.throw_item(pi, item, count);
        }
        if let Some(pos) = self.players[pi]
            .menu
            .as_ref()
            .filter(|m| matches!(m.kind, MenuKind::Chest(_) | MenuKind::Furnace(_)))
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
        player.look.equipment_dirty = true;
    }

    /// Refreshes other players looking into the same container.
    fn update_viewers_of_open_container(&mut self, pi: usize) {
        let Some(pos) = self.players[pi]
            .menu
            .as_ref()
            .filter(|m| matches!(m.kind, MenuKind::Chest(_) | MenuKind::Furnace(_)))
            .map(|m| m.pos)
        else {
            return;
        };
        let others: Vec<usize> = (0..self.players.len())
            .filter(|&i| {
                i != pi
                    && self.players[i]
                        .menu
                        .as_ref()
                        .is_some_and(|m| m.pos == pos || m.second == Some(pos))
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
        let Some(state) = self.world.block(pos) else {
            return;
        };
        let block = state.block().name;
        let (kind, menu_type, title) = match kind {
            "crafting" => (
                MenuKind::Crafting,
                "minecraft:crafting",
                "container.crafting",
            ),
            "chest" if double_chest_partner(&*self.world, pos, state).is_some() => (
                MenuKind::Chest(6),
                "minecraft:generic_9x6",
                "container.chestDouble",
            ),
            "chest" => {
                let title = match block {
                    "minecraft:barrel" => "container.barrel",
                    b if b.ends_with("shulker_box") => "container.shulkerBox",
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
            MenuKind::Crafting => 0,
        };
        // A double chest shows the "right" half first.
        let (pos, second) = match double_chest_partner(&*self.world, pos, state) {
            Some(other) if state.get("type") == Some("right") => (pos, Some(other)),
            Some(other) => (other, Some(pos)),
            None => (pos, None),
        };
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
            grid: vec![None; 9],
            second,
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
    pub(super) fn menu_closed(&mut self, entity_id: i32, _container_id: i32) {
        if let Some(pi) = self.players.iter().position(|p| p.entity_id == entity_id) {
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
                let put = if button == 0 { count } else { 1 }.min(max_stack(item));
                w.set(slot, Some((item, put)));
                w.player.cursor = (count > put).then_some((item, count - put));
            }
        }
        (Some((item, count)), Some((other, n))) => {
            if item == other {
                if !w.accepts(slot, item) {
                    // Take from output slots onto the cursor.
                    let add = n.min(max_stack(item) - count);
                    w.player.cursor = Some((item, count + add));
                    w.set(slot, Some((item, n - add)));
                    return;
                }
                let put = if button == 0 { count } else { 1 }.min(max_stack(item) - n);
                w.set(slot, Some((item, n + put)));
                w.player.cursor = (count > put).then_some((item, count - put));
            } else if w.accepts(slot, item) && count <= max_stack(item) {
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
            if kind == 2 && !creative {
                return;
            }
            let targets: Vec<Slot> = slots
                .iter()
                .filter_map(|&i| w.slots.get(i).copied())
                .filter(|&s| w.accepts(s, item) && w.get(s).is_none_or(|(o, _)| o == item))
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
            return;
        }
        let saved = self
            .world
            .block_entity(pos)
            .map(|e| Container::from_entity(&e, 54));
        if let Some(container) = self.containers.remove(&pos).or(saved) {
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
            let id = self.players[pi]
                .menu
                .as_ref()
                .map_or(0, |m| i32::from(m.id));
            self.close_menu(pi);
            self.players[pi].send(&p::ClientboundContainerClose {
                container_id: VarInt(id),
            });
            self.send_window(pi);
        }
    }
}

/// Block entity type stored for a container block.
fn entity_kind(block: &str) -> &'static str {
    match block {
        "minecraft:trapped_chest" => "minecraft:trapped_chest",
        "minecraft:barrel" => "minecraft:barrel",
        "minecraft:furnace" => "minecraft:furnace",
        "minecraft:blast_furnace" => "minecraft:blast_furnace",
        "minecraft:smoker" => "minecraft:smoker",
        b if b.ends_with("shulker_box") => "minecraft:shulker_box",
        _ => "minecraft:chest",
    }
}

impl Container {
    fn from_entity(e: &vanadite_world::BlockEntity, size: usize) -> Self {
        let mut slots = vec![None; size];
        for (slot, name, count) in &e.items {
            if let (Some(s), Some(id)) = (
                slots.get_mut(usize::from(*slot)),
                super::player::item_id(name),
            ) {
                *s = Some((id, i32::from(*count)));
            }
        }
        let mut furnace = [0; 4];
        for (f, v) in furnace.iter_mut().zip(&e.ints) {
            *f = u32::try_from(*v).unwrap_or(0);
        }
        Self { slots, furnace }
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
                    Some((
                        i as u8,
                        item_name(item)?.to_string(),
                        count.clamp(1, 255) as u8,
                    ))
                })
                .collect(),
            ints: if kind.ends_with("furnace") || kind == "minecraft:smoker" {
                self.furnace.iter().map(|&v| v as i32).collect()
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
            let Some(state) = self.world.block(pos) else {
                // Unloaded: keep it saved, drop it from memory.
                self.containers.remove(&pos);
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
            let before = (c.furnace, c.slots.clone());
            let recipe = c.slots[0].and_then(|(item, _)| super::crafting::cooking(kind, item));
            let output_fits = |c: &Container, (item, count): Stack| {
                c.slots[2].is_none_or(|(o, n)| o == item && n + count <= max_stack(item))
            };
            let can_cook = recipe.is_some_and(|(out, _, _)| output_fits(c, out));
            // Light new fuel when needed.
            if c.furnace[0] == 0
                && can_cook
                && let Some((fuel, n)) = c.slots[1]
                && let Some(ticks) = super::crafting::fuel_ticks(fuel)
            {
                c.furnace[0] = ticks;
                c.furnace[1] = ticks;
                c.slots[1] = if n > 1 {
                    Some((fuel, n - 1))
                } else {
                    super::crafting::crafting_remainder(fuel).map(|r| (r, 1))
                };
            }
            let burning = c.furnace[0] > 0;
            if burning {
                c.furnace[0] -= 1;
            }
            match recipe {
                Some((out, time, _)) if burning && can_cook => {
                    c.furnace[3] = time;
                    c.furnace[2] += 1;
                    if c.furnace[2] >= time {
                        c.furnace[2] = 0;
                        if let Some((item, n)) = c.slots[0] {
                            c.slots[0] = (n > 1).then_some((item, n - 1));
                        }
                        c.slots[2] = Some(match c.slots[2] {
                            Some((o, n)) => (o, n + out.1),
                            None => out,
                        });
                    }
                }
                _ => {
                    // Progress cools down when not cooking.
                    c.furnace[2] = c.furnace[2].saturating_sub(2);
                }
            }
            let lit = c.furnace[0] > 0;
            let changed = before.0 != c.furnace || before.1 != c.slots;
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
                let slots_changed = before.1
                    != self
                        .containers
                        .get(&pos)
                        .map(|c| c.slots.clone())
                        .unwrap_or_default();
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
    /// Puts furnaces of a newly loaded chunk that still have work back into the tick list.
    pub(super) fn resume_furnaces(&mut self, chunk: vanadite_world::ChunkPos) {
        let Some(entry) = self.world.loaded_chunk(chunk) else {
            return;
        };
        let active: Vec<BlockPos> = entry
            .read()
            .block_entities
            .iter()
            .filter(|(_, e)| {
                matches!(
                    e.kind.as_str(),
                    "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker"
                ) && (e.ints.first().is_some_and(|&b| b > 0)
                    || e.items.iter().any(|(s, _, _)| *s == 0))
            })
            .map(|(&(x, y, z), _)| BlockPos::new(x, y, z))
            .collect();
        for pos in active {
            self.load_container(pos, 3);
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
            o.block().name == state.block().name && o.get("type").is_some_and(|t| t != "single")
        })
        .map(|_| other)
}
