# ADR 0006: Plugins as WebAssembly components

- Status: accepted
- Date: 2026-12-12

## Context

Plugins must be isolated from the server and from each other: a broken or hostile plugin must
not crash the server, read files or open connections it was not allowed to, or stall the tick.
They must work on every supported platform from one build, and the API needs a version.

## Decision

- A plugin is a WebAssembly component targeting the `vanadite:plugin` world in
  `wit/plugin.wit`. The WIT package version is the API version. Plugins are usually written in
  Rust with the MIT-licensed SDK and built for `wasm32-wasip2`.
- The host uses Wasmtime with the component model. Each plugin gets its own store and
  instance.
- Plugins get a WASI environment with no files, no network, no environment variables and no
  arguments. An operator can grant a data directory (`/data`) or network access per plugin in
  `vanadite.toml`.
- Limits per plugin: a memory cap enforced by a store limiter, and a wall-clock limit per call
  enforced by epoch interruption. A trapped component instance cannot be entered again, so a
  plugin that traps, for example by exceeding a limit, is disabled and the server keeps
  running.
- Plugins run on the game thread between the parallel region phase and the next tick. They
  never hold references into game state: queries read a snapshot taken before the call or go
  through a narrow read-only view, and changes are queued as actions that the server applies
  in order after the call. This keeps plugin code out of the parallel phase and avoids
  re-entrancy.
- Block changes by players are applied in the region phase as before; plugins can veto them
  afterwards, in the same tick and before anything is broadcast, and the server restores the
  previous block.

## Consequences

- Plugins cannot block the tick for longer than the configured call timeout (50 ms by
  default), but many plugins with slow handlers can still slow the server down.
- The API is deliberately small at first. It grows in minor versions.
- Wasmtime adds noticeably to the build time and binary size.
- Plugins see game state as of the start of their call; their own changes become visible on
  the next call.
