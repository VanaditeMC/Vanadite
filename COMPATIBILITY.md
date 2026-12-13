# Compatibility

This page lists what Vanadite supports for **Minecraft: Java Edition 26.4 (protocol 778)**.
It is updated together with the code.

| Symbol | Meaning |
| --- | --- |
| 🟢 | Fully supported: complete and covered by reproducible tests |
| 🟡 | Partially supported: works with limitations listed in the notes |
| 🔴 | Known issues |
| ⚪ | Not implemented |

"Simulated client" means Vanadite's own test client (`crates/vanadite-testclient`). It
shares packet definitions with the server, so it cannot catch a layout mistake made on both
sides. Packet layouts were checked against the official server's class signatures, but a
feature only becomes 🟢 here once it has also been verified with the unmodified vanilla
client.

On 2026-12-13, the Windows workspace run passed 187 tests with no failures. One
external session-server test was ignored. Formatting and Clippy with warnings
denied passed. The two Fabric logins below used the corrected biome encoder
before the mining fix. The later mining checks used a Rust client.

## Networking and login

| Feature | Status | Notes |
| --- | --- | --- |
| Server list status and ping | 🟡 | Tested with the simulated client. MOTD is plain text. |
| Protocol version check | 🟡 | Other versions get a disconnect message naming 26.4. Tested with the simulated client. |
| Online mode (Mojang authentication, encryption) | 🟡 | The 26.4 X25519/HKDF key exchange is unit-tested against reference values produced by the official implementation. AES/CFB8 and the session-server check have unit tests. A full encrypted login with a real 26.4 client succeeded in a previous manual test. |
| Offline mode | 🟡 | Tested with the simulated client. Offline UUIDs match the common `OfflinePlayer:` scheme. |
| Network compression | 🟡 | Tested with the simulated client. |
| Configuration phase (registries, tags, features) | 🟡 | Registries are sent as references to the client's built-in `minecraft:core` pack. Clients without that pack are disconnected with a message. |
| Velocity modern forwarding | 🟡 | Server side of forwarding version 1. The signature check and the rejection of direct connections are unit-tested. Not yet tested with a real Velocity proxy. See [docs/forwarding.md](docs/forwarding.md). |
| VanaRelay forwarding | 🟡 | A Windows release build behind VanaRelay in `velocity` mode accepted a simulated client, switched it between two backends and rejected a direct connection. See [forwarding](docs/forwarding.md). The challenge-based `vanarelay` mode is integration-tested on the Vanadite side only; VanaRelay does not implement it yet. An online-mode VanaRelay instance forwarded two successful Fabric 26.4 logins to a Survival backend. A stock client and the original Velocity proxy still need separate tests. |
| Transfer packets, cookies | ⚪ | |

## Playing

| Feature | Status | Notes |
| --- | --- | --- |
| Joining the world | 🟡 | Simulated joins and manual Fabric 26.4 sessions on Windows, including an online-mode VanaRelay login and reconnect. Stock-client gameplay remains unverified. |
| Chunk streaming and unloading | 🟡 | Batches follow the reported client rate. The test client validates both 4096-entry containers in each overworld section. The normal-world TCP test checks biome boundaries at four heights. A Fabric 26.4 client disconnected on a mixed-biome chunk before the correction. Two joins through the proxy succeeded after the correction. |
| Block and sky light | 🟡 | Vertical and horizontal propagation, emission, attenuation and updates across loaded edges. Partial shapes and unloaded neighbours remain approximations. |
| Movement | 🔴 | A player reported snapping back while mining grass. The corrected flower-in-hand TCP test observes no additional teleport. Recheck client prediction, block acknowledgements and server position corrections in-game. Collision and speed validation are incomplete. |
| Other players | 🟡 | Movement, head rotation, sneaking, sprinting, arm swings, equipment, skin layers and gliding. Simulated clients cover visibility, movement, gliding and removal. |
| Elytra | 🟡 | Gliding state and wear. Fireworks remain unsupported. |
| Breaking blocks | 🟡 | Corrected the 26.4 action ordinals after a finished dig discarded the held stack. An independent ordinal test reproduced the failure and now verifies grass removal, dirt pickup and preservation of the held flowers. Bare-hand mining and diamond ore drops have TCP tests. Real-client retest of mining is pending. Loot conditions and status effects are incomplete. |
| Placing blocks | 🟡 | Orientation, slabs, stairs, doors, beds, double chests, waterlogging and support checks. Some special cases and neighbour updates are missing. |
| Chat and tab list | 🟡 | Unsigned broadcast chat. Player list includes game mode and latency. VanaRelay currently returns plain text for `/server`. Clickable destinations are pending in the proxy. |
| Game modes | 🟡 | Survival by default for new configurations. Permission checks on `/gamemode` and F3+F4. Adventure and spectator restrictions are incomplete. |
| Commands and permissions | 🟡 | [Supported commands](docs/commands.md), tab completion, operators, permissions, bans and whitelist. Selectors only target players. Most vanilla commands are missing. |
| Inventory | 🟡 | Pickup, drop, shift-click, number keys, offhand, drag, double-click, armour restrictions and cursor recovery. The server persists wear and up to eight enchantments per stack. Arbitrary custom components are missing. |
| Crafting and recipe book | 🟡 | Generated shaped, shapeless and transmute recipes, crafting remainders and tool repair. Grid and furnace placement, including bulk crafting. Simulated client checks the book packet ID and planks placement. The book is pre-unlocked. Special recipes and client display verification remain incomplete. |
| Containers and smelting | 🟡 | Shared chests, barrels, trapped chests and shulker boxes. Broken shulker boxes keep their contents as an item (`minecraft:container` component, also when broken in creative mode), which return when the box is placed again and survive restarts; a network test covers filling, mining, placing and a restart. Ender chests are private per player. Furnace, blast furnace and smoker progress, burn state and XP. Restart and multi-viewer tests cover selected paths. Broken shulker boxes spill contents. Other workstations are missing. |
| Health, food and damage | 🟡 | Exhaustion, saturation, hunger, eating, healing, starvation, fall, fire, lava, drowning, void and contact damage. Tests cover eating, hunger, armour, landing and damage cooldowns. Effects and damage sources are incomplete. |
| Death and respawn | 🟡 | Death screen, inventory and XP drops, keep inventory, reconnect while dead and respawn at world spawn. Personal bed spawn and sleep are missing. |
| Equipment, XP and enchantments | 🟡 | Durability, level curve, collectible XP, armour mitigation and selected enchantment effects, including Mending. `/enchant` checks generated definitions. Enchanting tables and anvils are missing. |
| Combat | 🟡 | Melee range, line of sight, cooldown, knockback and configurable PvP. Tests cover PvP on and off and a zombie chasing, attacking and yielding XP. No complete projectile, shield or effect simulation. |
| Zombie movement and sounds | 🟡 | Mobs walk with vanilla acceleration (speed squared on the ground, block friction times 0.91), keep walking through waypoints and take diagonal steps, so they no longer stop at every block centre. Ambient, step, hurt and death sounds of the five mobs, player hurt and fall sounds and the melee attack sounds are sent like the reference server: to everyone within range, without the hurt player for their own hurt sound. A dead mob stays visible for the 20-tick death animation and drops its experience afterwards. Unit tests cover speed and smooth progress, and a two-player network test checks one attack sound per hit, one hurt sound per non-lethal hit and one death sound for attacker and watcher. Not yet confirmed by ear with an unmodified client. |
| Block and footstep sounds | 🟡 | Other players see break particles and hear the break sound (level event 2001), hear the place sound with the reference volume and pitch, and hear footsteps, including combination and inside-step blocks such as carpet and snow layers. The player causing the sound plays it locally and gets nothing from the server. Block sound sets come from the generated `block_sound_set` registry. A two-player network test covers place, break and footsteps on both clients. Footsteps are counted per tick rather than per movement packet. Swimming and underwater step sounds, landing and hit sounds of blocks being mined, and the amethyst chime are not implemented. |
| Mobs and breeding | 🟡 | Cows, sheep, pigs, chickens and zombies. Limited overworld surface spawning, bounded pathfinding, food attraction, breeding and drops. Night spawn distance and a cow family surviving restart are tested. Spawn rules, movement, AI and persistence differ from vanilla. |
| Villagers, trades and bosses | ⚪ |  |
| Dropped items | 🟡 | Gravity, merging, pickup and despawn. Restart tests include items and XP. The grass regression checks distinct actions for finishing a dig, throwing one item and throwing a stack. Broader reports about drop behaviour still need in-game verification. |
| Crops and tools | 🟡 | Hoe, shovel and axe interactions, moisture, bone meal and sampled random ticks for wheat, carrots, potatoes, beetroots, sweet berries and nether wart. Planting wheat and fertilising it are tested. |
| Fluids and gravity | 🟡 | Scheduled flow, bucket use, source regeneration and hardening. Sand and other gravity blocks settle in block steps. Tests cover spreading water, obsidian and sand. Fluid routing and falling-entity physics are incomplete. |
| Hoppers and automated smelting | 🟡 | Five-slot menus, cooldown, collection, push and pull. A two-player barrel transfer spans a restart. Unit tests cover furnace faces, a full output destination and retained XP. Redstone locking and exact tick order are incomplete. |
| Block updates and redstone | 🟡 | Support checks, doors, trapdoors, gates and lever interaction. No full power propagation, circuit simulation or piston movement. |
| Time, weather and rules | 🟡 | World clocks, clear weather, rain, thunder and six persistent [gamerules](docs/commands.md). Rain start is tested. No lightning, gradual transitions or biome-specific weather. |
| Nether, End, portals, explosions, structures | ⚪ | Overworld only. |
| Advancements and custom datapacks | ⚪ |  |

Run `cargo test --locked -p vanadite-server --test join --test progression --test survival --test lighting --test vitals`
for the survival network tests. These exercises use a Rust client over TCP. They do not
establish parity with the original server or verify the stock client's GUI.

## World

| Feature | Status | Notes |
| --- | --- | --- |
| Vanadite World Format (VWF) chunk storage | 🟢 | Tests cover crash recovery (torn table writes, unpublished data), checksum detection, compaction, and a round trip of all block states and of block entities. Chunk payload version 2 adds block entities; version 1 chunks are still read. |
| Level, player and drop records | 🟡 | LEVL v4, PLYR v3 and DROP v1. The server reads earlier level and player versions. Back up before upgrading. Older builds cannot reopen the new records. See the [VWF specification](docs/vwf/SPEC.md). |
| World generation | 🟡 | Vanadite's own deterministic generator (`normal`, the default for new worlds): 27 vanilla biomes chosen from climate noise, oceans, rivers, mountains, caves with lava at the bottom, ores and stone variants, five tree types, plants, snow and ice. It is not vanilla terrain for a seed, and there are no structures, aquifers, lakes or the remaining biomes. Tests cover determinism, trees crossing chunk borders, dry spawn points and that oceans, trees, caves and ores occur. Worlds created with the older `terrain` generator keep it. |
| Vanilla-identical world generation | 🟡 | Opt-in `vanilla` generator: terrain, noise caves, aquifers, biomes, surface rules and spawn search follow the official generator for the seed. Noise values, density values, biomes and noise-stage columns matched the official 26.4 jar exactly for the sampled points of seeds 1 and 12345, and 1089 columns per seed differ in height by 0.6 blocks on average (see `docs/worldgen-comparison.md`). Surface rules have no automated comparison yet. Trees, plants and ores are Vanadite's own, not vanilla. There are no carvers, icebergs, vanilla features or structures. `normal` stays the default. |
| Anvil (`.mca`) import/export | ⚪ | Planned (phase 4). |
| Autosave and clean shutdown | 🟡 | Tick-boundary snapshots and a checksummed redo journal. A forced write failure and restart verify replay, including player death, drops, a barrel and a gamerule. Sudden power loss has not been tested. |

## Server and operations

| Feature | Status | Notes |
| --- | --- | --- |
| Region-based multithreading | 🟡 | Parallel player ticks and serial shared simulation. Two TCP clients test a split, remote menu closure, save, merge and restart. Concurrent block replacement and dirty tracking have unit tests. An eight-client loopback smoke test also observed one, two and then one active region. Large-scale contention is unmeasured. |
| Parallel chunk generation and loading | 🟡 | Uses a dedicated worker pool. |
| TOML configuration | 🟡 | Defaults are generated when the file is missing. Unknown keys and invalid values are rejected with the key name. |
| Console, TPS/MSPT, region statistics | 🟡 | CPU and RAM usage are not shown yet. |
| Crash reports | 🟡 | Panic reports and a separate recovery directory for emergency chunk salvage. Full panic recovery has not been tested. |
| Plugins (WASM) | 🟡 | WebAssembly components (API 0.1.0, see [docs/plugins.md](docs/plugins.md)) with events for join, quit, chat and block changes, commands with tab completion, permissions and scheduled tasks. Memory and call time limits and the file sandbox are tested with a real plugin, as is a plugin inside a running server. The API is small and not stable yet; no plugin reloading. |
| Performance targets (players, TPS) | ⚪ | No representative benchmark or sustained load test yet. |
