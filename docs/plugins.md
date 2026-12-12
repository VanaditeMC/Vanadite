# Plugins

Vanadite runs plugins as WebAssembly components (`*.wasm`). A plugin built once runs on every
platform. Plugins are written with the [Vanadite SDK](https://github.com/VanaditeMC/SDK), which
also contains the developer guide and examples. The API is defined in
[`wit/plugin.wit`](../wit/plugin.wit) (version 0.1.0); the design is described in
[ADR 0006](adr/0006-webassembly-component-plugins.md).

## Installing plugins

1. Put the `.wasm` file into the `plugins` directory next to `vanadite.toml`.
2. Restart the server. The log shows `Enabled plugin <name> <version>`, or why loading failed.
3. `/plugins` (operator level 2) lists loaded plugins.

Plugins are loaded in file-name order. Plugins cannot be reloaded while the server runs yet.

## Configuration

```toml
[plugins]
enabled = true
directory = "plugins"
memory_limit_mb = 64     # per plugin
call_timeout_ms = 50     # per call into a plugin

# Extra permissions, per file name without ".wasm". Everything is denied by default.
[plugins.grants.my_plugin]
filesystem = true   # read and write plugins/my_plugin/, seen by the plugin as /data
network = true      # TCP, UDP and DNS to any address
```

## Sandbox

- A plugin cannot read files, use the network, see environment variables or reach other
  plugins unless it is granted access as above.
- A plugin that exceeds its memory or time limit, or crashes, is disabled with an error in the
  log. The server and other plugins keep running. Restart the server to load it again.
- Plugins run on the game thread between ticks. A plugin with slow handlers can still slow
  the server down within its time limit.

## Permissions for plugin commands

Plugin commands use the plugin's permission nodes and default levels, configured like the
built-in commands in `permissions.toml` (see [commands.md](commands.md)). Built-in commands
take precedence over plugin commands with the same name.
