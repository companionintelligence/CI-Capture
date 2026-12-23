# Running CI for this repo

Automatic workflow triggers in this repository are **gated**: pushing does not
start a GitHub-hosted run any more. Checks run on local hardware, and the
workflows that remain are started deliberately.

Why: GitHub Actions was costing the org $563/month, almost all of it hosted
compute for checks that run just as well on hardware we already own.

Starting a gated workflow needs the [`gh` CLI](https://cli.github.com) and push
access. `--ref` matters - the workflow file is read from that branch, so a
workflow that only exists on your feature branch must be dispatched against it.

Full cross-repo runbook: `CI-Local-CICD/RUNBOOK.md` (regenerate with
`ci-local docs`). This file is generated - do not hand-edit.

---

Default branch: `main`

### Test locally

```bash
ci-local run --repo CI-Capture
```

Equivalent to:

```bash
cargo fmt --all --check   # optional
cargo clippy --all-targets -- -D warnings
cargo test --all
cargo build --release   # optional
```

### Run a check workflow on GitHub

**CI** — `ci.yml`

```bash
gh workflow run ci.yml --repo companionintelligence/CI-Capture --ref main
```

**Packages** — `packages.yml`

```bash
gh workflow run packages.yml --repo companionintelligence/CI-Capture --ref main
```

### Releases

Nothing runs without being asked. A pushed tag does not start `release.yml`: its
tag trigger is commented out. Start it by hand from the tag, as described in
[`RELEASING.md`](RELEASING.md#2-cut-a-production-release).
