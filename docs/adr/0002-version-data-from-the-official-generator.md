# ADR 0002: Version data from Mojang's official data generator

- Status: accepted
- Date: 2026-12-12

## Context

The server needs packet ids, block states, registry contents and tags for the exact client
version. Maintaining them by hand is error-prone. Redistributing Mojang's files is not
allowed.

## Decision

- `cargo xtask extract-data` resolves the latest stable release from Mojang's official
  version manifest and downloads that version's official server jar. It verifies the
  jar's SHA-1, then runs the built-in data generator (`--reports --server`) with a local
  Java runtime. The output is normalized into `data/generated/vanadite-data.json`.
- `vanadite-data/build.rs` turns that file into Rust constants and tables.
- Neither the jar nor generated data is committed. Both locations are git-ignored. CI runs
  the extraction itself.
- Java is needed only at development and build time. The Vanadite executable contains the
  generated tables and needs no Java.
- When the generator does not describe a wire layout, it is determined from public
  protocol documentation and the official jar's class signatures. These are used only for
  interoperability, and no code is copied.

## Consequences

- Updating to a new Minecraft version means running the extraction again and fixing the
  compile errors and tests that break.
- Building from source requires Java 25+ and network access once per version.
