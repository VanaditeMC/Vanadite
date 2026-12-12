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
| Velocity modern forwarding | ⚪ | Planned (phase 4). |
| VanaRelay forwarding | ⚪ | Planned (phase 6). |
| Transfer packets, cookies | ⚪ | |

## Playing

| Feature | Status | Notes |
| --- | --- | --- |
| Joining the world | 🟡 | Tested with the simulated client. Manually verified once with a real 26.4 client (Fabric with client-side performance mods), in online mode on Windows. |
| Chunk streaming and unloading | 🟡 | Chunks are sent in batches at the rate the client reports. Light: sky light only, propagating straight down. Block light is always zero. |
| Movement | 🟡 | Positions are accepted with a basic sanity check: at most 100 blocks per packet, and the position must be finite. There is no collision or speed validation. |
| Other players visible as entities | ⚪ | Players only appear in the tab list so far. |
| Breaking blocks (creative) | 🟡 | Tested with the simulated client. Reach is checked. |
| Breaking blocks (survival) | 🟡 | Mining time is not checked. Unbreakable blocks are protected. No drops. |
| Placing blocks | 🟡 | Only from the creative inventory. Placement uses the block's default state, so there is no orientation and no special placement rules. Placing is refused inside the player. Items whose block has a different name, such as seeds and redstone, cannot be placed. |
| Chat | 🟡 | Plain broadcast. Messages are not signed. |
| Tab list | 🟡 | Add, remove, game mode and latency. |
| Game modes | 🟡 | Switch modes with the console `gamemode` command. Survival lacks health, hunger, damage and an inventory. |
| Commands | 🟡 | Only the console and informational commands listed in the README. The command tree is not sent, so there is no tab completion. There are no permissions. |
| Inventory, items, crafting | ⚪ | |
| Entities, mobs, block entities | ⚪ | |
| Redstone, fluids, block updates | ⚪ | Blocks do not react to neighbours. |
| Day/night cycle, weather | ⚪ | |
| Nether, End, other dimensions | ⚪ | Overworld only. |

## World

| Feature | Status | Notes |
| --- | --- | --- |
| Vanadite World Format (VWF) chunk storage | 🟢 | Tests cover crash recovery (torn table writes, unpublished data), checksum detection, compaction and a round trip of all block states. |
| Level and player data (VWF) | 🟡 | Stores the seed, spawn point, game time, and each player's position, rotation, game mode and selected slot. Inventories are not stored yet. |
| World generation | 🟡 | Vanadite's own deterministic terrain and a flat generator. Not vanilla terrain: no caves, structures, trees or biomes besides plains. |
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
| Plugins (WASM) | ⚪ | Planned (phase 4). |
| Performance targets (players, TPS) | ⚪ | Not measured yet. No performance claims are made. |
