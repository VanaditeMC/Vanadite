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
- [x] Automated join with the simulated 26.4 client
- [x] Joined and reconnected through VanaRelay with a Fabric 26.4 client
- [ ] Verified with an unmodified vanilla client and covered by a repeatable test
- [x] World generation (own generator), chunk streaming, movement
- [x] Breaking and placing blocks, chat, tab list
- [x] VWF storage with crash-recovery tests; persistence of world and players
- [x] Region-based scheduling of player ticks
- [x] Other players visible as entities (integration test; not yet confirmed with two real clients)
- [x] Block light and lateral sky light, including updates across loaded chunk edges
- [x] Placement orientation and survival mining time tests
- [x] Commands with tab completion, operators, permission nodes, bans and a whitelist
- [x] Velocity and VanaRelay forwarding (server side)

## Phase 3: Vanilla mechanics

- [x] Exercise inventory moves, crafting, recipe placement, shared storage, smelting and hopper transfers
- [x] Test hunger, eating, fall damage, melee, death, respawn, mining XP and tool wear
- [x] Test crop planting, irrigation, gravity, night spawning, cattle breeding and zombie pursuit
- [x] Recover a partially written world checkpoint in an integration test
- [ ] Recheck grass mining, held stacks, drops and position corrections with a real client after fixing the action ordinals
- [x] Fix zombie movement and missing mob, combat, block and footstep audio (tests with two simulated clients)
- [ ] Confirm movement and audio with two unmodified clients
- [ ] Validate gameplay and packet layouts with a stock 26.4 client and a reference server
- [ ] Complete item components, recipe unlocks, special recipes, enchanting, anvils and workstations
- [ ] Complete movement validation, effects, sleep, combat and mob behaviour, including villagers and trades
- [ ] Extend lighting shapes, crop rules, fluid simulation, falling entities, weather and automated farms
- [ ] Implement redstone circuits, pistons, explosions, portals, dimensions, structures and bosses
- [x] Measure the own overworld generator against the official one (`docs/worldgen-comparison.md`)
- [x] Add a seed-exact `vanilla` generator interpreting the generated noise router, next to `normal`
- [ ] Add carvers, vanilla features and structures to the `vanilla` generator and decide on the default
- [ ] Expand gamerules, selector arguments and commands, advancements and datapacks
- [ ] Profile region workloads, checkpoint latency and memory under multiplayer load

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
