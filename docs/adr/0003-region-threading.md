# ADR 0003: Region-based threading with a lockstep tick

- Status: accepted
- Date: 2026-12-12

## Context

A single-threaded tick limits how many players and loaded areas a server can handle.
Running regions fully independently (each with its own tick clock) scales further, but it
makes cross-region interactions, ordering and item-duplication safety much harder to get
right.

## Decision

- The world is split into square **tiles** of 8 × 8 chunks. Every tick, the tiles that
  contain active objects (players for now) are grouped into **regions** with a union-find
  over tiles within one tile of each other. Regions therefore **merge** when players
  approach each other and **split** when they move apart. The grouping is recalculated
  each tick, so no region state has to be migrated.
- Regions are ticked **in parallel** on a configurable worker pool
  (`threads.region_workers`). Work stealing balances uneven regions.
- All regions share one tick clock (**lockstep**): the tick ends only when every region has
  finished. Vanilla timing semantics stay intact, and no region runs ahead.
- During the parallel phase a region only changes state it owns. That means its players,
  and chunks within its tiles, through per-chunk locks. Everything that affects other
  regions or global state goes into the region's **outbox**: block updates seen by players
  elsewhere, chat, commands, chunk load requests. Outboxes are applied **sequentially in a
  fixed order** after the parallel phase. This keeps results deterministic and lets no item
  or block exist in two regions at once.
- Chunk loading and generation run on a separate pool (`threads.chunk_workers`). Storage
  writes run on a dedicated thread. Network I/O runs on an async runtime
  (`threads.network_workers`). None of them blocks the tick.
- Chunks are kept in a store sharded 64 ways with a lock per chunk. No global world lock
  exists.

## Consequences

- Isolated groups of players scale across cores. Many players in one place form a single
  region, which then runs on one thread. Splitting large regions further would need finer
  ownership and is left for later.
- The slowest region decides the tick time. `status` shows per-region timings.
- Entities, block ticks and redstone must follow the same ownership and outbox rules when
  they are added.
