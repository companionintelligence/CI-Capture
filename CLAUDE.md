# CLAUDE.md — Companion Capture

## Platform role

**Companion Capture** (repo `CI-Capture`) sits in the **Capture** layer of the Companion Intelligence platform.

Architecture: `CI-Engineering/architecture/architecture.md`
Roadmap: `CI-Engineering/architecture/roadmap.md`
Issues: <https://github.com/companionintelligence/CI-Engineering/issues>

## What this repo does

Pure-Rust menu-bar / system-tray desktop app — a Companion Intelligence fork of Screenpipe that captures screenshots, system activity, and file edits and streams them to CI-Server.

## Stack

- Rust / Cargo (core capture engine)
- egui / eframe (windows) + tray-icon (menu bar)
- cargo-packager (installers: dmg, nsis, deb, AppImage)
- Screenpipe pipeline

## Key commands

```bash
# Install dependencies
cargo build

# Start development server / service
cargo run

# Run tests
cargo test

# Build for production
cargo build --release
```

## Package manager

**cargo** — use exclusively; do not mix with npm/yarn/pnpm/bun unless the repo explicitly requires it.

## Cross-repo connections

- Streams captured data to CI-Server (screenshots, system activity, file edits)
- Shares screenpipe pipeline with Companion-Pipe
- macOS TCC: signing identity required for consistent permissions

## Screenpipe ancestry

This repo forks the screenpipe capture engine. Keep that lineage in mind when merging upstream changes — CI-specific additions live in `src/ci/`.

## Multi-agent safety

Multiple AI agents work these repos in parallel. Never use `git reset --hard`, `git clean -f`, or any destructive git command without explicit confirmation from the user.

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
