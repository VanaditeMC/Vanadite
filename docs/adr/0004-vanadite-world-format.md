# ADR 0004: Vanadite World Format as the default storage

- Status: accepted
- Date: 2026-12-12

## Context

Anvil (`.mca`) stores chunks in 4 KiB sectors with a location table that is updated in
place. A crash during a write can leave a chunk pointing at partially written data, and
nothing detects corruption. Anvil also stores numeric and NBT data in a layout tied to
vanilla internals.

## Decision

Vanadite uses its own documented format, VWF, by default ([specification](../vwf/SPEC.md)):

- Region files with append-only chunk blobs and two checksummed slot tables. A write is
  published by writing the inactive table, which makes it atomic and crash-safe without
  a journal.
- CRC-32 for every blob, every table and every header.
- Compaction rewrites a file into a temporary file and atomically renames it.
- Block states and biomes are stored by name, so files do not depend on version-specific
  numeric ids.
- Each region file has its own lock, so different regions are read and written in parallel.
- An OS-level lock on `session.lock` prevents two processes from using the same world.

Anvil import and export will come as a separate converter that never overwrites source
worlds (phase 4).

## Consequences

- Vanilla tools cannot open VWF worlds directly until the converter exists.
- Rewriting a chunk appends a new copy. Space is reclaimed by compaction rather than reused
  in place.
