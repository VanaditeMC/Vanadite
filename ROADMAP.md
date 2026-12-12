# Roadmap

Phases are worked on in order. Dates are not promised. A feature counts as done only when
it is tested (see [COMPATIBILITY.md](COMPATIBILITY.md)).

## Phase 1: Foundation (done)

- [x] Cargo workspace, crate layout, lint and formatting rules
- [x] Version data extracted from the official data generator (`cargo xtask extract-data`)
- [x] Wire protocol: types, framing, compression, encryption, NBT
- [x] Continuous integration workflow: formatting, lints, tests, licence check and builds for
  Windows/Linux on x86-64/ARM64. Not yet active on GitHub.
- [x] Architecture decision records

## Phase 2: First playable server (in progress)

- [x] Status ping, login (online and offline), compression, configuration phase
- [x] Joining with an unmodified client: implemented and tested with the simulated client
- [x] Joined once with a real 26.4 client (Fabric with performance mods): manual test
- [ ] Verified with an unmodified vanilla client and covered by a repeatable test
- [x] World generation (own generator), chunk streaming, movement
- [x] Breaking and placing blocks, chat, tab list
- [x] VWF storage with crash-recovery tests; persistence of world and players
- [x] Region-based scheduling of player ticks
- [x] Other players visible as entities (integration test; not yet confirmed with two real clients)
- [ ] Block light and horizontal sky-light propagation
- [ ] Block placement states (orientation) and survival mining times
- [x] Commands with tab completion, operators, permission nodes, bans and a whitelist
- [x] Velocity and VanaRelay forwarding (server side)

## Phase 3: Vanilla mechanics

Inventories and items, entities and mobs, block updates, fluids, redstone, the day/night
cycle (basic version done), weather, health and hunger, the Nether and the End, vanilla
world generation, the remaining vanilla commands and selector arguments.

## Phase 4: Extensibility and interoperability

WASM component plugins with Wasmtime and WIT and the Vanadite SDK (first version done: API 0.1.0), and Anvil import/export with a converter that never overwrites source worlds.

## Phase 5: Distribution and performance

Pterodactyl and Pelican eggs, release channels (nightly, beta, stable) with checksums,
reproducible builds, load tests with simulated players, and published benchmarks with their
methodology.

## Phase 6: VanaRelay

The Vanadite proxy.

## Phase 7: Beta and first stable release

Security review, complete documentation, then the first stable release.
