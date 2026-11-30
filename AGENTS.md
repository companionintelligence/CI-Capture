# AGENTS.md — Companion Capture

## Platform context

Companion Capture (repo `CI-Capture`) is the **Capture** layer component of the Companion Intelligence platform — a private, local-first digital memory system.

Full architecture: `CI-Engineering/architecture/architecture.md`

## Repo summary

Pure-Rust menu-bar / system-tray desktop app — a Companion Intelligence fork of Screenpipe that captures screenshots, system activity, and file edits and streams them to CI-Server.

## Stack

- Rust / Cargo (core capture engine)
- egui / eframe (windows) + tray-icon (menu bar)
- cargo-packager (installers: dmg, nsis, deb, AppImage)
- Screenpipe pipeline

## Setup & commands

```bash
cargo build                  # build
cargo run   # dev
cargo test   # test
cargo build --release   # build
```

## Screenpipe ancestry

This repo forks the screenpipe capture engine. Keep that lineage in mind when merging upstream changes — CI-specific additions live in `src/ci/`.

## Git discipline

- Never `git reset --hard` or `git clean -f` without user confirmation.
- Commit messages: imperative mood, ≤ 72 chars.
- Reference CI-Engineering issues in PRs (e.g. `Closes companionintelligence/CI-Engineering#32`).

<!-- agent-sync:specs:begin -->
<!-- Managed by CI Agent Sync from .agent-configs/specs.toml. Edit the registry, then run `agentctl spec block --apply`. -->
## Specifications and verification

This repository keeps its formal and executable specifications in `.agent-configs/specs.toml`. Each entry names its tool, its artefacts, the code it covers and its `check` command.

1. Before you change behaviour that a registry entry covers, read the entry and its artefacts.
2. If the change alters a rule, change the spec first and make its check pass. A counterexample becomes a regression test before the fix.
3. Before you push, run each entry's check, or `agentctl spec check --repo .` where CI Agent Sync is installed. A skipped check is not a pass, and neither is a check that cannot find its toolchain: it fails a required entry and warns for any other.
4. A doc claim about behaviour cites a spec id, a claim id or a test. Do not type product facts by hand.
5. Do not weaken a spec without the owner's review: no assume, axiom, havoc, {:verify false}, deleted invariant, lowered bound or gate downgrade.
6. The PR body carries a verification block: which entries ran, on which commit, with which seed, bound or depth.

No entry has a check yet.

Planned: `offline-queue-durability` (quint, W10).

The registry format, the verification policy and the toolchain recipes are in CI-Agent-Sync's [integrations/verification/](https://github.com/companionintelligence/CI-Agent-Sync/tree/main/integrations/verification). Its skills are in [skills/](https://github.com/companionintelligence/CI-Agent-Sync/tree/main/skills): `npx skills add companionintelligence/CI-Agent-Sync`.
<!-- agent-sync:specs:end -->
