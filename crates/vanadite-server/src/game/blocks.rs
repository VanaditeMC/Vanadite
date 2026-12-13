//! Block behaviour: the state a block gets when it is placed (orientation, halves, connections,
//! wall variants), blocks made of two parts, interaction (doors, trapdoors, gates, levers),
//! shape updates of neighbours and blocks that break when they lose their support.
//!
//! Everything here works on block states and a read-only view of the world, so it can run on a
//! region worker (placement) as well as on the game thread (neighbour updates).

use vanadite_data::gameplay::block_in_tag;
use vanadite_data::{BlockState, Fluid, block_by_name};
use vanadite_world::BlockPos;

/// The six directions, in the order of the protocol's face ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Down,
    Up,
    North,
    South,
    West,
    East,
}

pub const HORIZONTAL: [Dir; 4] = [Dir::North, Dir::East, Dir::South, Dir::West];
pub const ALL: [Dir; 6] = [
    Dir::Down,
    Dir::Up,
    Dir::North,
    Dir::South,
    Dir::West,
    Dir::East,
];

impl Dir {
    pub fn from_face(face: i32) -> Option<Dir> {
        ALL.get(usize::try_from(face).ok()?).copied()
    }

    pub fn from_name(name: &str) -> Option<Dir> {
        ALL.into_iter().find(|d| d.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Dir::Down => "down",
            Dir::Up => "up",
            Dir::North => "north",
            Dir::South => "south",
            Dir::West => "west",
            Dir::East => "east",
        }
    }

    pub fn offset(self) -> (i32, i32, i32) {
        match self {
            Dir::Down => (0, -1, 0),
            Dir::Up => (0, 1, 0),
            Dir::North => (0, 0, -1),
            Dir::South => (0, 0, 1),
            Dir::West => (-1, 0, 0),
            Dir::East => (1, 0, 0),
        }
    }

    pub fn opposite(self) -> Dir {
        match self {
            Dir::Down => Dir::Up,
            Dir::Up => Dir::Down,
            Dir::North => Dir::South,
            Dir::South => Dir::North,
            Dir::West => Dir::East,
            Dir::East => Dir::West,
        }
    }

    pub fn is_horizontal(self) -> bool {
        !matches!(self, Dir::Down | Dir::Up)
    }

    pub fn clockwise(self) -> Dir {
        match self {
            Dir::North => Dir::East,
            Dir::East => Dir::South,
            Dir::South => Dir::West,
            Dir::West => Dir::North,
            d => d,
        }
    }

    pub fn counter_clockwise(self) -> Dir {
        self.clockwise().opposite()
    }

    pub fn axis(self) -> &'static str {
        match self {
            Dir::Down | Dir::Up => "y",
            Dir::North | Dir::South => "z",
            Dir::West | Dir::East => "x",
        }
    }

    /// The horizontal direction a player with this yaw looks at.
    pub fn from_yaw(yaw: f32) -> Dir {
        match ((yaw / 90.0 + 0.5).floor() as i32).rem_euclid(4) {
            0 => Dir::South,
            1 => Dir::West,
            2 => Dir::North,
            _ => Dir::East,
        }
    }

    /// The direction a player looks at most, including up and down.
    pub fn nearest_look(yaw: f32, pitch: f32) -> Dir {
        if pitch < -45.0 {
            Dir::Up
        } else if pitch > 45.0 {
            Dir::Down
        } else {
            Dir::from_yaw(yaw)
        }
    }
}

pub fn step(pos: BlockPos, dir: Dir) -> BlockPos {
    let (dx, dy, dz) = dir.offset();
    BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz)
}

/// Read access to blocks; `None` where the chunk is not loaded.
pub trait Blocks {
    fn get(&self, pos: BlockPos) -> Option<BlockState>;

    fn or_air(&self, pos: BlockPos) -> BlockState {
        self.get(pos).unwrap_or(BlockState::AIR)
    }
}

impl Blocks for vanadite_world::World {
    fn get(&self, pos: BlockPos) -> Option<BlockState> {
        self.block(pos)
    }
}

/// Everything known about a placement click.
#[derive(Debug, Clone, Copy)]
pub struct Click {
    /// The block that was clicked.
    pub clicked: BlockPos,
    /// The face that was clicked.
    pub face: Dir,
    /// Where on the face, relative to the clicked block's corner (0 to 1).
    pub cursor: (f32, f32, f32),
    pub yaw: f32,
    pub pitch: f32,
    pub sneaking: bool,
}

fn name(state: BlockState) -> &'static str {
    state.block().name
}

fn short(state: BlockState) -> &'static str {
    name(state).trim_start_matches("minecraft:")
}

fn state_of(block: &str) -> Option<BlockState> {
    block_by_name(block).map(|b| b.default_state)
}

/// The block an item places when it is not a block item of the same name.
pub fn block_for_item(item: &str) -> Option<&'static str> {
    Some(match item {
        "minecraft:wheat_seeds" => "minecraft:wheat",
        "minecraft:carrot" => "minecraft:carrots",
        "minecraft:potato" => "minecraft:potatoes",
        "minecraft:beetroot_seeds" => "minecraft:beetroots",
        "minecraft:melon_seeds" => "minecraft:melon_stem",
        "minecraft:pumpkin_seeds" => "minecraft:pumpkin_stem",
        "minecraft:torchflower_seeds" => "minecraft:torchflower_crop",
        "minecraft:pitcher_pod" => "minecraft:pitcher_crop",
        "minecraft:redstone" => "minecraft:redstone_wire",
        "minecraft:string" => "minecraft:tripwire",
        "minecraft:sweet_berries" => "minecraft:sweet_berry_bush",
        "minecraft:glow_berries" => "minecraft:cave_vines",
        "minecraft:cocoa_beans" => "minecraft:cocoa",
        "minecraft:water_bucket" => "minecraft:water",
        "minecraft:lava_bucket" => "minecraft:lava",
        "minecraft:powder_snow_bucket" => "minecraft:powder_snow",
        _ => return None,
    })
}

/// Wall-mounted variant of a block placed on a side face (torches, signs, banners, heads, fans).
fn wall_variant(block: &str) -> Option<BlockState> {
    let short = block.trim_start_matches("minecraft:");
    let candidates = [
        short
            .strip_suffix("torch")
            .map(|p| format!("{p}wall_torch")),
        short
            .strip_suffix("_hanging_sign")
            .map(|p| format!("{p}_wall_hanging_sign")),
        short
            .strip_suffix("_sign")
            .map(|p| format!("{p}_wall_sign")),
        short
            .strip_suffix("_banner")
            .map(|p| format!("{p}_wall_banner")),
        short
            .strip_suffix("_head")
            .map(|p| format!("{p}_wall_head")),
        short
            .strip_suffix("_skull")
            .map(|p| format!("{p}_wall_skull")),
        short.strip_suffix("_fan").map(|p| format!("{p}_wall_fan")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find_map(|n| state_of(&format!("minecraft:{n}")))
}

/// Blocks whose horizontal `facing` points where the player looks (instead of at the player).
fn faces_look_direction(short: &str) -> bool {
    short.ends_with("_stairs")
        || short.ends_with("_door")
        || short.ends_with("_bed")
        || short.ends_with("_fence_gate")
}

/// Six-way blocks that face the player.
fn faces_player_six_way(short: &str) -> bool {
    matches!(
        short,
        "piston"
            | "sticky_piston"
            | "dispenser"
            | "dropper"
            | "observer"
            | "barrel"
            | "command_block"
            | "chain_command_block"
            | "repeating_command_block"
            | "crafter"
    )
}

/// Whether a block is solid enough to support others on this face (full collision box).
pub fn sturdy(state: BlockState) -> bool {
    state.is_full_cube()
}

/// Computes the block changes for placing `item` (a block item) with `click`, into `target`.
/// Returns `None` when the block cannot be placed there.
pub fn place(
    item: &str,
    world: &dyn Blocks,
    click: &Click,
    target: BlockPos,
) -> Option<Vec<(BlockPos, BlockState)>> {
    let block = block_for_item(item).unwrap_or(item);
    let mut state = state_of(block)?;
    if state.is_air() {
        return None;
    }
    let existing = world.get(target)?;
    let look = Dir::from_yaw(click.yaw);

    // Wall variants on side faces, standing variants on top.
    if click.face.is_horizontal() {
        if let Some(wall) = wall_variant(block) {
            state = wall;
        }
    } else if click.face == Dir::Down
        && let Some(wall) = wall_variant(block)
        && !short(state).ends_with("hanging_sign")
    {
        // Torches and similar cannot hang from a ceiling; use the wall facing away.
        state = wall.with("facing", look.opposite().name());
    }
    let short_name = short(state);

    // Slabs merge into a double slab when clicked from the matching side.
    if state.has("type") && short_name.ends_with("_slab") && name(existing) == name(state) {
        let half = existing.get("type");
        let merges = (half == Some("bottom")
            && (click.face == Dir::Up || click.cursor.1 > 0.5 && click.face.is_horizontal()))
            || (half == Some("top")
                && (click.face == Dir::Down || click.cursor.1 < 0.5 && click.face.is_horizontal()));
        if merges || target != click.clicked {
            if half != Some("double") {
                return Some(vec![(
                    target,
                    existing.with("type", "double").with("waterlogged", "false"),
                )]);
            }
            return None;
        }
    }
    if !existing.is_replaceable() {
        return None;
    }

    // Generic properties.
    if let Some(axis) = state.get("axis")
        && axis != click.face.axis()
    {
        state = state.with("axis", click.face.axis());
    }
    if state.has("facing") {
        state = state.with("facing", facing_for(state, short_name, click, look).name());
    }
    if state.has("face") {
        let face = match click.face {
            Dir::Up => "floor",
            Dir::Down => "ceiling",
            _ => "wall",
        };
        state = state.with("face", face);
        if face != "wall" {
            state = state.with("facing", look.name());
        }
    }
    let top_half = click.face == Dir::Down || (click.face != Dir::Up && click.cursor.1 > 0.5);
    if matches!(state.get("half"), Some("top" | "bottom")) {
        state = state.with("half", if top_half { "top" } else { "bottom" });
    }
    if short_name.ends_with("_slab") {
        state = state.with("type", if top_half { "top" } else { "bottom" });
    }
    if state.has("rotation") {
        let rotation = (((click.yaw + 180.0) * 16.0 / 360.0 + 0.5).floor() as i32).rem_euclid(16);
        state = state.with("rotation", &rotation.to_string());
    }
    if state.has("hanging") {
        state = state.with(
            "hanging",
            if click.face == Dir::Down {
                "true"
            } else {
                "false"
            },
        );
    }
    if state.has("attachment") {
        let attachment = match click.face {
            Dir::Up => "floor",
            Dir::Down => "ceiling",
            _ => "single_wall",
        };
        state = state.with("attachment", attachment);
        if click.face.is_horizontal() {
            state = state.with("facing", click.face.opposite().name());
        } else {
            state = state.with("facing", look.name());
        }
    }
    if state.has("waterlogged") {
        let source =
            existing.fluid() == Fluid::Water && existing.get("level").is_none_or(|l| l == "0");
        state = state.with("waterlogged", if source { "true" } else { "false" });
    }
    if short_name.ends_with("_door") {
        state = state.with("hinge", door_hinge(click, look));
    }
    if short_name == "chest" || short_name == "trapped_chest" {
        state = chest_type(world, target, state, click);
    }

    // Support.
    if !supported(world, target, state) {
        return None;
    }

    let mut changes = vec![(target, shape_update(world, target, state))];

    // Second halves.
    if state.get("half") == Some("lower") {
        let above = step(target, Dir::Up);
        if !world.get(above)?.is_replaceable() {
            return None;
        }
        changes.push((above, state.with("half", "upper")));
    } else if state.get("part") == Some("foot") {
        let facing = state.get("facing").and_then(Dir::from_name).unwrap_or(look);
        let head = step(target, facing);
        if !world.get(head)?.is_replaceable() || !supported(world, head, state) {
            return None;
        }
        changes.push((head, state.with("part", "head")));
    }
    // A placed double chest turns its neighbour into the other half.
    if let Some(kind @ ("left" | "right")) = state.get("type")
        && (short_name == "chest" || short_name == "trapped_chest")
        && let Some(facing) = state.get("facing").and_then(Dir::from_name)
    {
        let side = if kind == "left" {
            facing.clockwise()
        } else {
            facing.counter_clockwise()
        };
        let other = step(target, side);
        if let Some(o) = world.get(other) {
            changes.push((
                other,
                o.with("type", if kind == "left" { "right" } else { "left" }),
            ));
        }
    }
    Some(changes)
}

fn facing_for(state: BlockState, short: &str, click: &Click, look: Dir) -> Dir {
    let six_way = state.with("facing", "up") != state;
    let attached_to_face = short.contains("wall_")
        || short.ends_with("_wall_fan")
        || short == "ladder"
        || short == "end_rod"
        || short == "lightning_rod"
        || short.contains("amethyst_bud")
        || short == "amethyst_cluster"
        || short.ends_with("shulker_box")
        || short == "tripwire_hook";
    if attached_to_face {
        return if click.face.is_horizontal() || six_way {
            click.face
        } else {
            look.opposite()
        };
    }
    if short == "hopper" {
        let f = click.face.opposite();
        return if f == Dir::Up { Dir::Down } else { f };
    }
    if short.ends_with("_trapdoor") {
        return if click.face.is_horizontal() {
            click.face
        } else {
            look.opposite()
        };
    }
    if short.ends_with("anvil") {
        return look.clockwise();
    }
    if six_way {
        let near = Dir::nearest_look(click.yaw, click.pitch);
        return if faces_player_six_way(short) {
            near.opposite()
        } else {
            click.face
        };
    }
    if faces_look_direction(short) {
        look
    } else {
        look.opposite()
    }
}

fn door_hinge(click: &Click, facing: Dir) -> &'static str {
    // Hinge on the side of the door that was not clicked.
    let (cx, _, cz) = click.cursor;
    let right = match facing {
        Dir::North => cx > 0.5,
        Dir::South => cx < 0.5,
        Dir::West => cz < 0.5,
        Dir::East => cz > 0.5,
        _ => false,
    };
    if right { "right" } else { "left" }
}

fn chest_type(world: &dyn Blocks, pos: BlockPos, state: BlockState, click: &Click) -> BlockState {
    if click.sneaking {
        return state.with("type", "single");
    }
    let Some(facing) = state.get("facing").and_then(Dir::from_name) else {
        return state;
    };
    for (side, kind) in [
        (facing.counter_clockwise(), "left"),
        (facing.clockwise(), "right"),
    ] {
        if let Some(n) = world.get(step(pos, side))
            && name(n) == name(state)
            && n.get("type") == Some("single")
            && n.get("facing") == Some(facing.name())
        {
            // The new chest is `kind` when its partner is on that side, seen from the front.
            let kind = if kind == "left" { "right" } else { "left" };
            return state.with("type", kind);
        }
    }
    state.with("type", "single")
}

/// The direction of the block a state hangs on or stands on, if it needs one.
pub fn support_direction(state: BlockState) -> Option<Dir> {
    let s = short(state);
    if let Some(face) = state.get("face") {
        return match face {
            "floor" => Some(Dir::Down),
            "ceiling" => Some(Dir::Up),
            _ => state
                .get("facing")
                .and_then(Dir::from_name)
                .map(Dir::opposite),
        };
    }
    if s.contains("wall_torch")
        || s.ends_with("_wall_sign")
        || s.ends_with("_wall_banner")
        || s.ends_with("_wall_fan")
        || s == "ladder"
        || s == "tripwire_hook"
        || s == "cocoa"
    {
        let facing = state.get("facing").and_then(Dir::from_name)?;
        return Some(if s == "cocoa" {
            facing
        } else {
            facing.opposite()
        });
    }
    if s.ends_with("_wall_hanging_sign") {
        return None;
    }
    if s.ends_with("_hanging_sign") {
        return Some(Dir::Up);
    }
    if state.get("hanging") == Some("true") {
        return Some(Dir::Up);
    }
    if state.get("half") == Some("upper") {
        return Some(Dir::Down);
    }
    let floor = s.ends_with("torch")
        || s.ends_with("_sign")
        || s.ends_with("_banner")
        || s.ends_with("_carpet")
        || s.ends_with("_pressure_plate")
        || s.ends_with("_door")
        || s.ends_with("rail")
        || s.ends_with("_sapling")
        || s.ends_with("_mushroom")
        || s.ends_with("_tulip")
        || s.ends_with("candle")
        || matches!(
            s,
            "short_grass"
                | "fern"
                | "dead_bush"
                | "tall_grass"
                | "large_fern"
                | "sunflower"
                | "lilac"
                | "rose_bush"
                | "peony"
                | "dandelion"
                | "poppy"
                | "blue_orchid"
                | "allium"
                | "azure_bluet"
                | "oxeye_daisy"
                | "cornflower"
                | "lily_of_the_valley"
                | "wither_rose"
                | "torchflower"
                | "wheat"
                | "carrots"
                | "potatoes"
                | "beetroots"
                | "melon_stem"
                | "pumpkin_stem"
                | "torchflower_crop"
                | "pitcher_crop"
                | "sweet_berry_bush"
                | "sugar_cane"
                | "cactus"
                | "redstone_wire"
                | "repeater"
                | "comparator"
                | "snow"
                | "lantern"
                | "soul_lantern"
                | "flower_pot"
                | "bamboo"
                | "nether_wart"
                | "pink_petals"
        );
    floor.then_some(Dir::Down)
}

/// Whether `state` may stay at `pos` (it has the support it needs).
pub fn supported(world: &dyn Blocks, pos: BlockPos, state: BlockState) -> bool {
    let s = short(state);
    if state.get("half") == Some("upper") {
        // Checked through the lower half.
        let below = world.or_air(step(pos, Dir::Down));
        return name(below) == name(state);
    }
    let Some(dir) = support_direction(state) else {
        return true;
    };
    let support = world.or_air(step(pos, dir));
    let ss = short(support);
    let on = |tag: &str| block_in_tag(name(support), tag);
    match s {
        "wheat" | "carrots" | "potatoes" | "beetroots" | "torchflower_crop" | "pitcher_crop" => {
            on("minecraft:supports_crops")
        }
        "melon_stem" | "pumpkin_stem" => on("minecraft:supports_stem_crops"),
        "nether_wart" => on("minecraft:supports_nether_wart"),
        "sugar_cane" => ss == "sugar_cane" || on("minecraft:supports_sugar_cane"),
        "cactus" => ss == "cactus" || on("minecraft:supports_cactus"),
        "dead_bush" => on("minecraft:supports_dry_vegetation"),
        "wither_rose" => on("minecraft:supports_wither_rose"),
        _ if s.ends_with("_sapling")
            || matches!(
                s,
                "short_grass"
                    | "fern"
                    | "tall_grass"
                    | "large_fern"
                    | "sweet_berry_bush"
                    | "sunflower"
                    | "lilac"
                    | "rose_bush"
                    | "peony"
                    | "pink_petals"
            )
            || block_in_tag(name(state), "minecraft:flowers") =>
        {
            on("minecraft:supports_vegetation")
        }
        _ if s.ends_with("_mushroom") => !support.is_air() && !support.is_replaceable(),
        _ if s.ends_with("_carpet") || s == "snow" || s.ends_with("_pressure_plate") => {
            !support.is_air() && !support.is_replaceable()
        }
        _ if s.ends_with("_door") => sturdy(support),
        _ => {
            sturdy(support)
                || (dir == Dir::Down
                    && !support.collision_boxes().is_empty()
                    && !s.contains("wall"))
        }
    }
}

/// Recomputes a state that depends on its neighbours: fence, pane, bar and wall connections,
/// stair shapes and snowy grass.
pub fn shape_update(world: &dyn Blocks, pos: BlockPos, state: BlockState) -> BlockState {
    let s = short(state);
    let mut state = state;
    if s.ends_with("_fence") || s.ends_with("_pane") || s == "iron_bars" || s.ends_with("_bars") {
        for dir in HORIZONTAL {
            let n = world.or_air(step(pos, dir));
            let connects = connects_to(state, n, dir);
            state = state.with(dir.name(), if connects { "true" } else { "false" });
        }
    } else if s.ends_with("_wall") && state.has("up") {
        let mut sides = 0;
        for dir in HORIZONTAL {
            let n = world.or_air(step(pos, dir));
            let connects = connects_to(state, n, dir);
            sides += i32::from(connects);
            state = state.with(dir.name(), if connects { "low" } else { "none" });
        }
        let straight = (state.get("north") != Some("none")) == (state.get("south") != Some("none"))
            && (state.get("east") != Some("none")) == (state.get("west") != Some("none"))
            && (state.get("north") != Some("none")) != (state.get("east") != Some("none"));
        let above = world.or_air(step(pos, Dir::Up));
        let up = !(straight && sides == 2) || !above.is_air() && short(above).ends_with("_wall");
        state = state.with("up", if up { "true" } else { "false" });
    } else if s.ends_with("_stairs") {
        state = state.with("shape", stair_shape(world, pos, state));
    } else if state.has("snowy") {
        let above = short(world.or_air(step(pos, Dir::Up)));
        let snowy = above == "snow" || above == "snow_block" || above == "powder_snow";
        state = state.with("snowy", if snowy { "true" } else { "false" });
    }
    state
}

fn connects_to(state: BlockState, n: BlockState, dir: Dir) -> bool {
    let s = short(state);
    let ns = short(n);
    if n.is_air() {
        return false;
    }
    if s.ends_with("_fence") {
        let wooden = s != "nether_brick_fence";
        let same_kind = ns.ends_with("_fence") && (ns != "nether_brick_fence") == wooden;
        same_kind || (ns.ends_with("_fence_gate") && gate_along(n, dir)) || solid_side(n)
    } else if s.ends_with("_wall") {
        ns.ends_with("_wall")
            || ns.ends_with("_pane")
            || ns.ends_with("bars")
            || (ns.ends_with("_fence_gate") && gate_along(n, dir))
            || solid_side(n)
    } else {
        ns.ends_with("_pane") || ns.ends_with("bars") || ns.ends_with("_wall") || solid_side(n)
    }
}

/// Whether a fence gate in state `gate` lines up with a connection in direction `dir`.
fn gate_along(gate: BlockState, dir: Dir) -> bool {
    gate.get("facing")
        .and_then(Dir::from_name)
        .is_some_and(|f| f.axis() != dir.axis())
}

fn solid_side(n: BlockState) -> bool {
    let s = short(n);
    sturdy(n) && !s.ends_with("leaves") && !matches!(s, "barrier" | "pumpkin" | "melon")
}

fn stair_shape(world: &dyn Blocks, pos: BlockPos, state: BlockState) -> &'static str {
    let Some(facing) = state.get("facing").and_then(Dir::from_name) else {
        return "straight";
    };
    let half = state.get("half");
    let stair = |dir: Dir| {
        let n = world.or_air(step(pos, dir));
        (short(n).ends_with("_stairs") && n.get("half") == half)
            .then(|| n.get("facing").and_then(Dir::from_name))
            .flatten()
    };
    // Behind: outer corner; in front: inner corner.
    if let Some(back) = stair(facing)
        && back.axis() != facing.axis()
        && stair(back.opposite()) != Some(facing)
    {
        return if back == facing.counter_clockwise() {
            "outer_left"
        } else {
            "outer_right"
        };
    }
    if let Some(front) = stair(facing.opposite())
        && front.axis() != facing.axis()
        && stair(front) != Some(facing)
    {
        return if front == facing.counter_clockwise() {
            "inner_left"
        } else {
            "inner_right"
        };
    }
    "straight"
}

/// Result of right-clicking a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Interaction {
    /// Blocks changed (door opened...).
    Changed(Vec<(BlockPos, BlockState)>),
    /// A container or workstation should open.
    Open(&'static str),
    /// Nothing happens; the item in hand may be used.
    Pass,
}

/// What right-clicking a block does, without an item being used.
pub fn interact(world: &dyn Blocks, pos: BlockPos, state: BlockState) -> Interaction {
    let s = short(state);
    let toggles = (s.ends_with("_door") && s != "iron_door")
        || (s.ends_with("_trapdoor") && s != "iron_trapdoor")
        || s.ends_with("_fence_gate");
    if toggles && let Some(open) = state.get("open") {
        let value = if open == "true" { "false" } else { "true" };
        let mut changes = vec![(pos, state.with("open", value))];
        if let Some(half) = state.get("half").filter(|_| s.ends_with("_door")) {
            let other = step(pos, if half == "lower" { Dir::Up } else { Dir::Down });
            if let Some(o) = world.get(other).filter(|o| name(*o) == name(state)) {
                changes.push((other, o.with("open", value)));
            }
        }
        return Interaction::Changed(changes);
    }
    if s == "lever"
        && let Some(powered) = state.get("powered")
    {
        let value = if powered == "true" { "false" } else { "true" };
        return Interaction::Changed(vec![(pos, state.with("powered", value))]);
    }
    match s {
        "crafting_table" => Interaction::Open("crafting"),
        "hopper" => Interaction::Open("hopper"),
        "chest" | "trapped_chest" | "barrel" => Interaction::Open("chest"),
        "ender_chest" => Interaction::Open("ender_chest"),
        "furnace" | "blast_furnace" | "smoker" => Interaction::Open("furnace"),
        _ if s.ends_with("shulker_box") => Interaction::Open("chest"),
        _ => Interaction::Pass,
    }
}

/// The other part of a two-block structure (door, bed, tall plant), if `pos` holds one.
pub fn other_part(world: &dyn Blocks, pos: BlockPos, state: BlockState) -> Option<BlockPos> {
    let other = match (state.get("half"), state.get("part")) {
        (Some("lower"), _) => step(pos, Dir::Up),
        (Some("upper"), _) => step(pos, Dir::Down),
        (_, Some(part)) => {
            let facing = state.get("facing").and_then(Dir::from_name)?;
            step(
                pos,
                if part == "foot" {
                    facing
                } else {
                    facing.opposite()
                },
            )
        }
        _ => return None,
    };
    world
        .get(other)
        .filter(|o| name(*o) == name(state))
        .map(|_| other)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use vanadite_data::default_state;

    use super::*;

    #[derive(Default)]
    struct Map(HashMap<(i32, i32, i32), BlockState>);

    impl Blocks for Map {
        fn get(&self, pos: BlockPos) -> Option<BlockState> {
            Some(
                self.0
                    .get(&(pos.x, pos.y, pos.z))
                    .copied()
                    .unwrap_or(if pos.y < 0 || pos.x < 0 {
                        default_state("minecraft:stone")
                    } else {
                        BlockState::AIR
                    }),
            )
        }
    }

    fn click(face: Dir, yaw: f32) -> Click {
        Click {
            clicked: BlockPos::new(0, -1, 0),
            face,
            cursor: (0.5, 1.0, 0.5),
            yaw,
            pitch: 10.0,
            sneaking: false,
        }
    }

    fn place_one(item: &str, c: &Click) -> BlockState {
        let map = Map::default();
        place(item, &map, c, BlockPos::new(0, 0, 0)).expect("placed")[0].1
    }

    #[test]
    fn logs_follow_the_clicked_face() {
        let log = place_one("minecraft:oak_log", &click(Dir::Up, 0.0));
        assert_eq!(log.get("axis"), Some("y"));
        let log = place_one("minecraft:oak_log", &click(Dir::East, 0.0));
        assert_eq!(log.get("axis"), Some("x"));
    }

    #[test]
    fn furnaces_face_the_player_and_stairs_face_away() {
        // Yaw 180: looking north.
        let furnace = place_one("minecraft:furnace", &click(Dir::Up, 180.0));
        assert_eq!(furnace.get("facing"), Some("south"));
        let stairs = place_one("minecraft:oak_stairs", &click(Dir::Up, 180.0));
        assert_eq!(stairs.get("facing"), Some("north"));
        assert_eq!(stairs.get("half"), Some("bottom"));
        let mut top = click(Dir::North, 180.0);
        top.cursor.1 = 0.8;
        assert_eq!(
            place_one("minecraft:oak_stairs", &top).get("half"),
            Some("top")
        );
    }

    #[test]
    fn torches_on_walls_and_slabs_merge() {
        let wall = place_one("minecraft:torch", &click(Dir::East, 0.0));
        assert_eq!(short(wall), "wall_torch");
        assert_eq!(wall.get("facing"), Some("east"));

        let mut map = Map::default();
        map.0.insert(
            (0, 0, 0),
            default_state("minecraft:oak_slab").with("type", "bottom"),
        );
        let mut c = click(Dir::Up, 0.0);
        c.clicked = BlockPos::new(0, 0, 0);
        let merged = place("minecraft:oak_slab", &map, &c, BlockPos::new(0, 0, 0)).expect("merge");
        assert_eq!(merged[0].1.get("type"), Some("double"));
    }

    #[test]
    fn doors_and_beds_have_two_parts() {
        let map = Map::default();
        let door = place(
            "minecraft:oak_door",
            &map,
            &click(Dir::Up, 0.0),
            BlockPos::new(0, 0, 0),
        )
        .expect("door");
        assert_eq!(door.len(), 2);
        assert_eq!(door[1].0, BlockPos::new(0, 1, 0));
        assert_eq!(door[1].1.get("half"), Some("upper"));
        let bed = place(
            "minecraft:red_bed",
            &map,
            &click(Dir::Up, 0.0),
            BlockPos::new(0, 0, 0),
        )
        .expect("bed");
        assert_eq!(bed[1].0, BlockPos::new(0, 0, 1));
        assert_eq!(bed[1].1.get("part"), Some("head"));
    }

    #[test]
    fn fences_connect_and_doors_open() {
        let mut map = Map::default();
        map.0
            .insert((1, 0, 0), default_state("minecraft:oak_fence"));
        let fence = place(
            "minecraft:oak_fence",
            &map,
            &click(Dir::Up, 0.0),
            BlockPos::new(0, 0, 0),
        )
        .expect("fence")[0]
            .1;
        assert_eq!(fence.get("east"), Some("true"));
        assert_eq!(fence.get("north"), Some("false"));

        let door = default_state("minecraft:oak_door");
        map.0.insert((0, 0, 0), door);
        map.0.insert((0, 1, 0), door.with("half", "upper"));
        let Interaction::Changed(changes) = interact(&map, BlockPos::new(0, 0, 0), door) else {
            panic!("door did not open");
        };
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|(_, s)| s.get("open") == Some("true")));
    }

    #[test]
    fn plants_need_soil() {
        let map = Map::default();
        assert!(
            place(
                "minecraft:poppy",
                &map,
                &click(Dir::Up, 0.0),
                BlockPos::new(0, 0, 0)
            )
            .is_none()
        );
        let mut map = Map::default();
        map.0
            .insert((0, -1, 0), default_state("minecraft:grass_block"));
        assert!(
            place(
                "minecraft:poppy",
                &map,
                &click(Dir::Up, 0.0),
                BlockPos::new(0, 0, 0)
            )
            .is_some()
        );
        assert!(
            place(
                "minecraft:wheat_seeds",
                &map,
                &click(Dir::Up, 0.0),
                BlockPos::new(0, 0, 0)
            )
            .is_none()
        );
    }
}

/// Write access for neighbour updates.
pub trait BlocksMut: Blocks {
    fn set(&self, pos: BlockPos, state: BlockState) -> Option<BlockState>;
}

impl BlocksMut for vanadite_world::World {
    fn set(&self, pos: BlockPos, state: BlockState) -> Option<BlockState> {
        self.set_block(pos, state)
    }
}

/// What remains when a block is removed: water for waterlogged blocks, otherwise air.
pub fn remains(state: BlockState) -> BlockState {
    if state.get("waterlogged") == Some("true") {
        vanadite_data::default_state("minecraft:water")
    } else {
        BlockState::AIR
    }
}

/// A block changed by a neighbour update; `broken` blocks lost their support and drop items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Update {
    pub pos: BlockPos,
    pub old: BlockState,
    pub new: BlockState,
    pub broken: bool,
}

/// Updates the neighbours of changed blocks: recomputes connections and breaks blocks that lost
/// their support or their other half, repeating for every block that changed.
pub fn neighbor_updates(world: &dyn BlocksMut, changed: &[BlockPos]) -> Vec<Update> {
    const LIMIT: usize = 4096;
    let mut queue: std::collections::VecDeque<BlockPos> = changed.iter().copied().collect();
    let mut out = Vec::new();
    while let Some(origin) = queue.pop_front() {
        if out.len() >= LIMIT {
            break;
        }
        for dir in ALL {
            let pos = step(origin, dir);
            let Some(state) = world.get(pos) else {
                continue;
            };
            if state.is_air() {
                continue;
            }
            let two_part =
                matches!(state.get("half"), Some("lower" | "upper")) || state.has("part");
            let lost_half = two_part && other_part(world, pos, state).is_none();
            let new = if lost_half || !supported(world, pos, state) {
                remains(state)
            } else {
                shape_update(world, pos, state)
            };
            if new != state && world.set(pos, new).is_some() {
                out.push(Update {
                    pos,
                    old: state,
                    new,
                    broken: new.is_air() || name(new) != name(state),
                });
                queue.push_back(pos);
            }
        }
    }
    out
}
