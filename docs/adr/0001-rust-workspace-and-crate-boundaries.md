# ADR 0001: Rust workspace and crate boundaries

- Status: accepted
- Date: 2026-12-12

## Context

Vanadite must be an independent, fast, single-binary Minecraft server that tracks only the
latest stable Minecraft version. Version-specific details (packet ids, registries, block
states) change with every release, while most of the engine does not.

## Decision

Vanadite is one Cargo workspace with these crates, ordered by dependency:

1. `vanadite-data`: version data generated at build time, and nothing else.
2. `vanadite-protocol`: version-independent wire types, framing, compression, encryption and
   NBT.
3. `vanadite-packets`: packet layouts of the targeted version.
4. `vanadite-world`: world model, generation, chunk store and region scheduler. It has no
   network or file-format code.
5. `vanadite-vwf`: on-disk format. It depends on `vanadite-world` only through the
   `ChunkStorage` trait.
6. `vanadite-server`: networking, sessions, the game loop and commands.
7. `vanadite`: the executable (arguments, logging, console).
8. `vanadite-testclient`: the simulated client, used only by tests.

Lints deny `unsafe` code across the workspace. `unwrap` and `todo!` produce warnings, and
CI fails on warnings.

## Consequences

- A Minecraft update mostly touches `vanadite-data` (regenerated) and `vanadite-packets`.
- Storage formats and the network layer can be tested without each other.
- Some types are converted at crate borders, for example `Position` ↔ `BlockPos`.
