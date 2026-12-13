//! Short, bounded A* searches on supported cells. Keep the best partial path when
//! the destination is blocked or too distant to reach in one search.
use super::{Pos, center};
use crate::game::blocks::{Blocks, Dir, HORIZONTAL, step};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use vanadite_world::BlockPos;

fn clear(world: &dyn Blocks, pos: BlockPos) -> bool {
    world.get(pos).is_some_and(|s| {
        s.collision_boxes().is_empty()
            && s.fluid() == vanadite_data::Fluid::None
            && !matches!(
                s.block().name,
                "minecraft:fire" | "minecraft:soul_fire" | "minecraft:sweet_berry_bush"
            )
    })
}

pub(super) fn stands(world: &dyn Blocks, pos: BlockPos) -> bool {
    world
        .get(step(pos, Dir::Down))
        .is_some_and(|s| s.is_full_cube() && s.block().name != "minecraft:magma_block")
        && clear(world, pos)
        && clear(world, step(pos, Dir::Up))
}

fn adjacent(world: &dyn Blocks, from: BlockPos, dir: Dir) -> Option<BlockPos> {
    let mut at = step(from, dir);
    if !clear(world, at) {
        let up = step(at, Dir::Up);
        return (clear(world, step(step(from, Dir::Up), Dir::Up)) && stands(world, up))
            .then_some(up);
    }
    for _ in 0..=3 {
        if stands(world, at) {
            return Some(at);
        }
        if !clear(world, at) || !clear(world, step(at, Dir::Up)) {
            return None;
        }
        at = step(at, Dir::Down);
    }
    None
}

pub(super) fn path(world: &dyn Blocks, from: BlockPos, to: BlockPos) -> VecDeque<Pos> {
    let h = |p: BlockPos| (p.x - to.x).abs() + (p.z - to.z).abs() + (p.y - to.y).abs();
    let mut queue = BinaryHeap::from([Reverse((h(from), 0, from.x, from.y, from.z))]);
    let mut visited = HashMap::from([(from, (0, from))]);
    let mut end = from;
    for _ in 0..128 {
        let Some(Reverse((_, cost, x, y, z))) = queue.pop() else {
            break;
        };
        let pos = BlockPos::new(x, y, z);
        if cost > visited[&pos].0 {
            continue;
        }
        if h(pos) < h(end) {
            end = pos
        }
        if end == to {
            break;
        }
        for dir in HORIZONTAL {
            let Some(p) = adjacent(world, pos, dir) else {
                continue;
            };
            let new = cost + 1 + (p.y - pos.y).abs();
            if visited.get(&p).is_some_and(|(old, _)| *old <= new) {
                continue;
            }
            visited.insert(p, (new, pos));
            queue.push(Reverse((new + h(p), new, p.x, p.y, p.z)));
        }
    }
    let mut path = VecDeque::new();
    while end != from {
        path.push_front(center(end));
        end = visited[&end].1;
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_data::{BlockState, default_state};
    struct Map;
    impl Blocks for Map {
        fn get(&self, p: BlockPos) -> Option<BlockState> {
            if p.z.abs() > 2 {
                return None;
            }
            Some(
                if p.y < 0 || (p.x == 1 && p.z == 0 && p.y < 2) || (p.x == 3 && p.y == 0) {
                    default_state("minecraft:stone")
                } else {
                    BlockState::AIR
                },
            )
        }
    }
    #[test]
    fn detours_around_wall_and_climbs_one_block() {
        let end = BlockPos::new(4, 0, 0);
        let route = path(&Map, BlockPos::new(0, 0, 0), end);
        assert_eq!(route.back(), Some(&center(end)));
        assert!(route.iter().any(|p| p.2 != 0.5));
        assert!(route.iter().any(|p| p.1 == 1.0));
        assert!(!route.contains(&(1.5, 0.0, 0.5)));
        assert!(path(&Map, BlockPos::new(0, 0, 0), BlockPos::new(0, 0, 300)).len() <= 128);
    }
}
