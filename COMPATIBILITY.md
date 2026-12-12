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

## Networking and login

| Feature | Status | Notes |
| --- | --- | --- |
| Server list status and ping | 🟡 | Tested with the simulated client. MOTD is plain text. |
| Protocol version check | 🟡 | Other versions get a disconnect message naming 26.4. Tested with the simulated client. |
| Online mode (Mojang authentication, encryption) | 🟡 | The 26.4 X25519/HKDF key exchange is unit-tested against reference values produced by the official implementation. AES/CFB8 and the session-server check are unit-tested, and a live session-server request is tested. A full encrypted login with a real 26.4 client succeeded in a manual test. |
| Offline mode | 🟡 | Tested with the simulated client. Offline UUIDs match the common `OfflinePlayer:` scheme. |
| Network compression | 🟡 | Tested with the simulated client. |
| Configuration phase (registries, tags, features) | 🟡 | Registries are sent as references to the client's built-in `minecraft:core` pack. Clients without that pack are disconnected with a message. |
| Velocity modern forwarding | 🟡 | Server side of forwarding version 1. The signature check and the rejection of direct connections are unit-tested. Not yet tested with a real Velocity proxy. See [docs/forwarding.md](docs/forwarding.md). |
| VanaRelay forwarding | 🟡 | The current VanaRelay speaks Velocity modern forwarding, and Vanadite in `velocity` mode works behind it: join, server switching, refusal of direct connections and of a wrong secret were tested by hand with the test client (see [docs/forwarding.md](docs/forwarding.md)). The challenge-based `vanarelay` mode is integration-tested on the Vanadite side only; VanaRelay does not implement it yet. Not yet tested with a real client through the proxy. |
| Transfer packets, cookies | ⚪ | |

## Playing

| Feature | Status | Notes |
| --- | --- | --- |
| Joining the world | 🟡 | Tested with the simulated client. Manually verified once with a real 26.4 client (Fabric with client-side performance mods), in online mode on Windows. |
| Chunk streaming and unloading | 🟡 | Chunks are sent in batches at the rate the client reports. Light: sky light only, propagating straight down; plants and glass let it through, water, ice and leaves dim it. Block light is always zero. |
| Movement | 🟡 | Positions are accepted with a basic sanity check: at most 100 blocks per packet, and the position must be finite. There is no collision or speed validation. |
| Other players visible as entities | 🟡 | Movement, head rotation, sneaking, sprinting, arm swings, held items, armour, skin layers and elytra gliding. The packet layouts were decoded with the official codecs, and an integration test covers spawning, movement, gliding and despawning. Not yet confirmed with two real clients. |
| Elytra | 🟡 | The server sets and clears the gliding state like the reference. Durability and fireworks are not implemented. Not yet confirmed with a real client. |
| Breaking blocks (creative) | 🟡 | Tested with the simulated client. Reach is checked. |
| Breaking blocks (survival) | 🟡 | Mining time is not checked. Unbreakable blocks are protected. No drops. |
| Placing blocks | 🟡 | Only from the creative inventory. Placement uses the block's default state, so there is no orientation and no special placement rules. Placing is refused inside the player. Items whose block has a different name, such as seeds and redstone, cannot be placed. |
| Chat | 🟡 | Plain broadcast. Messages are not signed. |
| Tab list | 🟡 | Add, remove, game mode and latency. |
| Game modes | 🟡 | `/gamemode` and the F3+F4 switcher, both permission-checked. Survival lacks health, hunger and damage. |
| Commands and tab completion | 🟡 | See [docs/commands.md](docs/commands.md). The command tree was decoded with the official codec, and an integration test covers `/op`, `/tp`, `/give`, F3+F4 and bans. Selector arguments, `^` coordinates, item components and most vanilla commands are missing. |
| Operators, permissions, bans, whitelist | 🟡 | Stored as TOML. Unit and integration tests. No plugin API for permissions yet. |
| Inventory | 🟡 | The inventory is saved and restored, and `/give` and `/clear` work. Survival pickup, dropping and crafting are not implemented. |
| Crafting, item use | ⚪ | |
| Mobs, other entities, block entities | ⚪ | Players are the only entities. |
| Redstone, fluids, block updates | ⚪ | Blocks do not react to neighbours. |
| Day/night cycle | 🟡 | The time advances, is saved, and is controlled with `/time`. The time packet was decoded with the official codec. The `doDaylightCycle` rule cannot be changed in game yet. |
| Weather | ⚪ | |
| Nether, End, other dimensions | ⚪ | Overworld only. |

## World

| Feature | Status | Notes |
| --- | --- | --- |
| Vanadite World Format (VWF) chunk storage | 🟢 | Tests cover crash recovery (torn table writes, unpublished data), checksum detection, compaction and a round trip of all block states. |
| Level and player data (VWF) | 🟡 | Stores the seed, spawn point, game time, time of day, and each player's position, rotation, game mode, selected slot and inventory. |
| World generation | 🟡 | Vanadite's own deterministic generator (`normal`, the default for new worlds): 27 vanilla biomes chosen from climate noise, oceans, rivers, mountains, caves with lava at the bottom, ores and stone variants, five tree types, plants, snow and ice. It is not vanilla terrain for a seed, and there are no structures, aquifers, lakes or the remaining biomes. Tests cover determinism, trees crossing chunk borders, dry spawn points and that oceans, trees, caves and ores occur. Worlds created with the older `terrain` generator keep it. |
| Vanilla-identical world generation | ⚪ | |
| Anvil (`.mca`) import/export | ⚪ | Planned (phase 4). |
| Autosave and clean shutdown | 🟡 | Autosave runs in the background. Shutdown is tested by the integration test's restart. |

## Server and operations

| Feature | Status | Notes |
| --- | --- | --- |
| Region-based multithreading | 🟡 | Players are grouped into regions each tick. Regions merge and split dynamically and run in parallel. The scheduler logic is unit-tested. Only player handling runs per region so far. |
| Parallel chunk generation and loading | 🟡 | Uses a dedicated worker pool. |
| TOML configuration | 🟡 | Defaults are generated when the file is missing. Unknown keys and invalid values are rejected with the key name. |
| Console, TPS/MSPT, region statistics | 🟡 | CPU and RAM usage are not shown yet. |
| Crash reports | 🟡 | Written on panic. After a crash, loaded chunks get an emergency save. |
| Plugins (WASM) | 🟡 | WebAssembly components (API 0.1.0, see [docs/plugins.md](docs/plugins.md)) with events for join, quit, chat and block changes, commands with tab completion, permissions and scheduled tasks. Memory and call time limits and the file sandbox are tested with a real plugin, as is a plugin inside a running server. The API is small and not stable yet; no plugin reloading. |
| Performance targets (players, TPS) | ⚪ | Not measured yet. No performance claims are made. |
