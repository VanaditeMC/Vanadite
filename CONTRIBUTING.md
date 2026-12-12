# Contributing to Vanadite

Thank you for helping! Please read the organization-wide
[Code of Conduct](https://github.com/VanaditeMC/.github/blob/main/CODE_OF_CONDUCT.md) first.

## Before you start

- Open an issue to discuss larger changes before you write code.
- Report security problems privately as described in [SECURITY.md](SECURITY.md).

## Clean-room rules

Vanadite is an independent implementation.

- Do **not** copy code from Minecraft, from decompiled or deobfuscated sources, or from other
  server or proxy software (for example Paper, Spigot, Folia, PumpkinMC, Velocity or
  BungeeCord). Studying public documentation and observing behaviour is fine.
- Do not commit Mojang files or data generated from them. Version data is produced locally
  by `cargo xtask extract-data` and is git-ignored.
- Only submit work you wrote yourself or are allowed to contribute under the GPL-3.0.

## Development setup

```sh
cargo xtask extract-data          # needs Java 25+ once per Minecraft version
cargo test --workspace
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
```

Tests that need internet access are ignored by default. Run them with
`cargo test --workspace -- --include-ignored`.

## Pull requests

- Keep each pull request focused on one change, and explain why it is needed.
- Add or update tests for every behaviour you change. Update
  [COMPATIBILITY.md](COMPATIBILITY.md) when support changes. A feature becomes 🟢 only when
  tests prove it.
- Record significant design decisions as an ADR in [docs/adr](docs/adr).
- Default-on optimizations must not change vanilla game mechanics.
- Never claim performance numbers without a reproducible benchmark.
- New dependencies need a reason and a license compatible with GPL-3.0. CI checks this with
  `cargo deny`.
- Write commit messages in clear English, using the imperative mood.
