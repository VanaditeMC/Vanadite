# 0007. Shared game state and world checkpoints

## Context

A chest and a player can exchange items within one tick. Writing the inventory
before another thread takes its chunk snapshot can duplicate or lose those items.
An atomic rename of each record alone cannot make that transfer durable.

## Decision

Region workers handle player state and submit interactions. The game thread applies
shared inventory operations, melee, mob simulation, hoppers and world updates in
phases. Open menus pin their backing chunks. At a tick boundary the game thread
captures dirty chunk versions together with players, pending disconnects, level,
scheduled updates, mobs, drops and XP. A reconnect uses the latest staged player
state until the matching snapshot has committed.

The storage worker compresses chunks, publishes a checksummed redo journal and
applies it through the same region handles used for loading. Recovery runs under the
world lock. Dirty flags clear only for the captured versions. Shutdown queues one
final batch and propagates errors. A game thread panic writes salvage chunks in a
separate recovery directory to protect the last consistent checkpoint.

## Consequences

The journal adds disk traffic and peak memory. Capturing dirty chunks adds work on
the game thread. Measure both under load. A crash before publication can roll back
recent play. The current format covers the overworld. Shared simulation remains
serial and requires profiling before moving additional work into region workers.

See the [VWF specification](../vwf/SPEC.md) and the interrupted save, reconnect,
shared chest and hopper tests in `crates/vanadite-server/tests/progression.rs`.
