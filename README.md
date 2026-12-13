# Vanadite

Vanadite is an independent Minecraft: Java Edition server written in Rust. It is built
for unmodified vanilla clients and does not fork or contain code from Mojang or any other
server. It is designed around region-based multithreading from the start.

> **Pre-alpha.** Survival is under development. The automated tests use a simulated
> 26.4 client. Verification with an unmodified client is still pending. See
> [COMPATIBILITY.md](COMPATIBILITY.md) and [ROADMAP.md](ROADMAP.md).
> Use a disposable world or a backup. Saving upgrades world and player records,
> which older builds cannot read.

## Supported Minecraft version

Vanadite targets only the **latest stable release**, determined from Mojang's official
version manifest. This build targets **Minecraft 26.4 (protocol 778)**.

## Features in this build

- Server list status with MOTD, player count and icon.
- Online mode with Mojang authentication and encryption (on by default). Offline mode can
  be enabled for trusted setups.
- Network compression.
- Configuration phase with the vanilla registries and tags.
- Joining the world, chunk streaming, movement, tab list and chat.
- Survival mining, item drops, tool wear, armour, experience, food, damage and respawning.
- Crafting, recipe placement, storage containers, smelting and hopper transfers.
- Block and sky light, farming, basic fluids and weather, four farm animals and zombies.
- Vanadite's own world generator with biomes, rivers, mountains, caves, ores and trees (this is
  **not** vanilla terrain), an opt-in `vanilla` generator that reproduces the official terrain,
  biomes and surface for a seed (with Vanadite's own trees, plants and ores), and a flat generator.
- The Vanadite World Format (VWF, `.vnd`): crash-safe, checksummed and compressed chunk
  storage. See the [specification](docs/vwf/SPEC.md).
- Players are grouped into regions that are ticked in parallel on a worker pool.
- Other players are visible with their skins, armour, held items, sneaking and elytra
  gliding.
- Commands with tab completion, operators, permission nodes, bans and a whitelist.
- Velocity modern forwarding and VanaRelay forwarding.
- WebAssembly plugins with memory and time limits; see [docs/plugins.md](docs/plugins.md) and
  the [SDK](https://github.com/VanaditeMC/SDK).
- TPS/MSPT and region statistics, autosave, clean shutdown and crash
  reports.

## Running Vanadite

Vanadite is a single executable with no runtime dependencies. No Java is needed.

```sh
./vanadite            # Windows: vanadite.exe
```

On first start Vanadite writes `vanadite.toml` with commented defaults and creates the
world in `world/`. Join with your Minecraft client at `localhost` (default port 25565).

Command-line options:

| Option | Meaning |
| --- | --- |
| `--dir <directory>` | Server directory for the world, `server-icon.png` and crash reports (default: current directory) |
| `--config <file>` | Configuration file (default: `vanadite.toml` in the server directory) |
| `--port <port>` | Listen on this port instead of the configured one (used by hosting panels) |
| `--version` | Print the version |

Set the `RUST_LOG` environment variable to change log verbosity, for example
`RUST_LOG=debug`.

### Commands and permissions

The console and players share one set of commands, including `/tp`, `/give`, `/gamemode`,
`/time`, `/op`, `/ban` and `/whitelist`. Players get tab completion for the commands they
may use. Operators and permission nodes are kept in `ops.toml` and `permissions.toml` in the
server directory. See [docs/commands.md](docs/commands.md). Stopping with Ctrl+C or SIGTERM
also saves the world.

### Configuration

All options are documented in the generated `vanadite.toml`. Invalid values are reported
with the name of the offending key. A `server-icon.png` (64×64 PNG) in the server
directory replaces the built-in icon.

New players join in **survival mode** by default (`default_game_mode`). Existing
configuration files and returning players keep their previous mode.

## Building from source

Requirements:

- Rust (stable, see `rust-version` in `Cargo.toml`).
- Java 25 or newer, **at development time only**: version-specific data (packet ids, block
  states, registries, tags) is produced by Mojang's official data generator, which runs
  from the official server jar. Generated data is not committed to this repository.

```sh
cargo xtask extract-data   # downloads the official server jar, runs the data generator
cargo build --release      # produces target/release/vanadite
cargo test --workspace
```

With the official reports and pack files already cached, `cargo xtask rebuild-gameplay`
refreshes the gameplay tables entirely in Rust. Run this after updating from a build
whose generated data predates the enchantment definitions.

`cargo xtask check-version` compares the targeted version with Mojang's version manifest.

## Project layout

| Crate | Purpose |
| --- | --- |
| `vanadite` | The executable |
| `vanadite-server` | Networking, login, configuration phase, game loop, commands |
| `vanadite-world` | Chunks, paletted containers, world generation, chunk store, region scheduler |
| `vanadite-vwf` | Vanadite World Format storage |
| `vanadite-packets` | Packet layouts of the targeted version |
| `vanadite-protocol` | Wire types, framing, compression, encryption, NBT |
| `vanadite-data` | Version data generated from the official data generator |
| `vanadite-testclient` | Simulated client used by integration tests |
| `xtask` | Data extraction and version tooling |

Architecture decisions are recorded in [docs/adr](docs/adr).

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md). Please report vulnerabilities privately as
described in [SECURITY.md](SECURITY.md).

## License

Vanadite is licensed under the [GNU General Public License v3.0](LICENSE).

Vanadite is not an official Minecraft product and is not approved by or associated with
Mojang or Microsoft. "Minecraft" is a trademark of Mojang AB.
