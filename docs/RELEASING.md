# Building & releasing Companion Capture with GitHub Actions

This is the runbook for producing Companion Capture builds — the same GitHub-Actions
model CI-Hub uses (per-OS runners, code signing + notarization, environment
channels and a `latest.json` manifest). If you just want to **produce installers
to test**, jump to [Build a dev release](#1-build-a-dev-release-no-secrets-needed).

## The workflows

| Workflow | File | Started | Produces |
|---|---|---|---|
| **CI** | [`ci.yml`](../.github/workflows/ci.yml) | by hand | build & test on macOS/Linux/Windows — **no artifacts** |
| **Desktop Release** | [`release.yml`](../.github/workflows/release.yml) | by hand | native installers (`.dmg` / `.exe` / `.deb` / `.AppImage` / Arch) as run artifacts; with `dry_run` off, also a GitHub Release and the `dl.ci.computer` feed |
| **Packages** | [`packages.yml`](../.github/workflows/packages.yml) | by hand, or by Desktop Release | Linux container image; pushed to `ghcr.io/companionintelligence/ci-capture` only with `publish` |
| **Publish package managers** | [`publish-package-managers.yml`](../.github/workflows/publish-package-managers.yml) | by hand, or by Desktop Release | Homebrew cask and Scoop manifest; pull requests opened only with `publish` |

The push, pull-request and tag triggers are commented out in the workflow files
(the `ci-local:gated` blocks), so nothing here starts on its own. A Desktop
Release started by hand is a [dry run](#dry-runs) unless `dry_run` is unticked.

"Building these versions" = the **Desktop Release** workflow. It runs
`cargo-packager` on each OS's own runner and, when publishing, attaches the
installers to a GitHub Release, exactly like CI-Hub's `desktop-release.yml`.

### How it compares to CI-Hub

**Same:** per-OS installer matrix, Apple Developer-ID signing + notarization,
Windows Azure Artifact Signing, `dev`/`production` environment channels, a
generated `latest.json` manifest and SHA-256 checksums. The signing secrets are
**shared with CI-Hub** (same names, same vault entries) — see
[`DESKTOP-RELEASE-SECRETS.md`](DESKTOP-RELEASE-SECRETS.md).

**Not yet:** a publishing run uploads the installers, `manifest.json` and
`latest.json` to `dl.ci.computer/applet/`, but unlike CI-Hub the app has no
updater that reads them. For now, updating means installing the new version
(by hand, or with `brew upgrade` / `scoop update`).

---

## Dry runs

`dry_run` is on by default. Such a run checks the inputs, runs the preflight
tests, builds the installers of the chosen platforms and keeps them as artifacts
of the run for 7 days. It signs and notarizes as a publishing run does, with the
signing secrets configured for the chosen environment, and a `production` dry run
follows the production rules: it runs from the release tag and needs the signing
secrets of the macOS and Windows installers it builds.

A dry run does not:

- create a GitHub Release or a tag, or upload anything to R2;
- write `latest.json`, `SHA256SUMS` or `.asc` signatures, which the release job
  makes, so a missing `LINUX_GPG_PRIVATE_KEY` shows up only when publishing;
- open pull requests on the tap or the bucket, or build or push the container
  image, even with `publish_packages`;
- give the build `SENTRY_DSN`, so its installers have crash reporting compiled
  out.

Untick `dry_run` (`-f dry_run=false`) to publish. That run builds everything
again; it does not take over a dry run's installers. Dry runs queue apart from
publishing runs of the same tag.

A ref runs the copy of `release.yml` it holds. Tags up to `v0.2.0-alpha.10` have
no `dry_run` input, so a manual run from one of them publishes.

---

## 1. Build a dev release (no secrets needed)

This is the fastest way to get real, downloadable installers for all three OSes
off any branch. A dry run needs no secrets: without signing secrets macOS is
ad-hoc signed and Windows/Linux are unsigned.

**Step 1 — set the version.** The workflow's preflight refuses to build unless
`Cargo.toml`'s `version` matches the tag **exactly, including the prerelease
suffix**. On your branch, bump it to the prerelease version and commit:

```toml
# Cargo.toml
version = "0.1.0-dev.1"
```

```bash
git commit -am "chore: 0.1.0-dev.1" && git push
```

**Step 2 — dispatch the workflow.** On GitHub:

**Actions** → **Desktop Release** → **Run workflow**, then set:

| Field | Value |
|---|---|
| Use workflow from | your branch |
| `tag` | `v0.1.0-dev.1` (must match `Cargo.toml`, and **must** contain a `-` suffix) |
| `dry_run` | on (the default) for installers only; off also publishes a prerelease, which needs the R2 secrets |
| `prerelease` | `true` |
| `environment` | `dev` |
| `platforms` | `all` (or `macos-only` / `linux-only` / `windows-only`) |
| `publish_arm64` | off (see [ARM64 builds](#arm64-builds)) |
| `publish_packages` | off (ignored for `dev`) |

**Result:** the installers in the run's **Artifacts** (`companion-capture-*`, and
`preview-companion-capture-*` for the ARM64 previews). With `dry_run` off, also a
**prerelease** GitHub Release tagged `v0.1.0-dev.1` with the installers,
`latest.json`, and `SHA256SUMS`.

> **Rules the workflow enforces for dev runs** (it will fail fast, with a clear
> error, otherwise): the tag must be a prerelease (contain `-`), `prerelease`
> must be `true`, and `Cargo.toml` must match the tag version. This keeps dev
> runs from ever consuming a real `v0.1.0` production tag.

---

## 2. Cut a production release

Production builds run **from the release tag** and require the full signing
secrets to be configured (the workflow refuses to produce an unsigned production
build). In the commands below, replace `X.Y.Z` with the new version, one that has
no tag yet.

```bash
# 1. Bump Cargo.toml to the release version and commit it to main
#    version = "X.Y.Z"
git commit -am "chore: release X.Y.Z"

# 2. Tag that commit and push the tag
git tag vX.Y.Z
git push origin vX.Y.Z

# 3. Optional: a dry run from the tag builds and signs, and publishes nothing
gh workflow run release.yml --ref vX.Y.Z \
  -f tag=vX.Y.Z -f environment=production -f prerelease=false

# 4. Publish: run Desktop Release from the tag with dry_run off
gh workflow run release.yml --ref vX.Y.Z \
  -f tag=vX.Y.Z -f environment=production -f prerelease=false -f dry_run=false
```

For a prerelease such as `vX.Y.Z-beta.1`, leave `prerelease` at its default,
`true`. In the Actions UI, select the **tag ref** (not a branch) in "Use workflow
from", or the run stops with "Production desktop releases must run from the
matching release tag ref". Add `publish_packages=true` to the publishing run to
open the Homebrew and Scoop pull requests and push the ghcr.io image as well (see
[Package managers](#package-managers-and-the-container-image)).

**Signing requirements** (validated for `production`):

- **macOS** — `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_ID`,
  `APPLE_PASSWORD`, `APPLE_TEAM_ID` → Developer-ID signed **and** notarized.
- **Windows** — the `AZURE_*` Artifact-Signing secrets → signed `.exe`.
- **Linux** — `LINUX_GPG_PRIVATE_KEY` → detached `.asc` signatures.

Set these as **GitHub Environment secrets** on the `production` (and `dev`)
environments. Full inventory, CI-Hub copy list, and the Azure OIDC federated-
credential subjects are in
[`DESKTOP-RELEASE-SECRETS.md`](DESKTOP-RELEASE-SECRETS.md).

---

## What a release contains

Every Desktop Release with `dry_run` off publishes:

- **Installers** — `.dmg` (macOS arm64 + Intel), `-setup.exe` (Windows NSIS),
  `.deb` + `.AppImage` + Arch `pacman` package (Linux x86_64), all built
  `--features rich-extractors`. With `publish_arm64`, also `.deb` + `.AppImage`
  (Linux ARM64) and `-setup.exe` (Windows ARM64).
- **`latest.json`** — machine-readable manifest (version, channel, per-asset
  size + sha256, source commit, workflow run URL).
- **`CompanionCapture-<tag>-SHA256SUMS.txt`** — checksums for every asset.
- **`.asc`** detached GPG signatures (when `LINUX_GPG_PRIVATE_KEY` is set).

There are no build-provenance attestations.

### Verify a download

```bash
shasum -a 256 -c CompanionCapture-v0.1.0-SHA256SUMS.txt
```

---

## Signing tiers at a glance

| Secrets configured | macOS | Windows | Linux |
|---|---|---|---|
| none (dev) | ad-hoc signed (Gatekeeper warns; right-click → Open) | unsigned (SmartScreen warns) | unsigned |
| Apple only | Developer-ID signed + notarized | unsigned | unsigned |
| Apple + Azure | signed + notarized | Azure-signed | unsigned |
| + `LINUX_GPG_PRIVATE_KEY` | signed + notarized | Azure-signed | detached `.asc` |

Publishing a production release **requires** the secrets for the platforms it
builds (Apple, Azure, and the Linux GPG key); dev builds need no signing secrets.

---

## ARM64 builds

Desktop Release also builds ARM64 for Linux and Windows whenever that OS is
selected:

| Platform | Runner | Installers |
|---|---|---|
| Linux ARM64 | `ubuntu-22.04-arm` (native) | `.deb`, `.AppImage` |
| Windows ARM64 | `windows-latest` (cross-compiled on x64) | `-setup.exe` |

By default they are **previews**: unsigned `preview-companion-capture-*`
artifacts on the run, left out of the GitHub Release and `dl.ci.computer`. A
separate **Preview** job builds them. The release does not wait for it, a preview
that fails does not fail the run, and it runs outside the release environment
with a read-only token and without `SENTRY_DSN`, so crash reporting is compiled
out. Try them on real hardware, then run with `publish_arm64=true` to build them
like the x86_64 installers: signed, required to succeed and, with `dry_run` off,
published.

- Publishing a tag again without `publish_arm64` leaves the ARM64 installers of
  the earlier run on the release. `latest.json` no longer lists them, and the
  Scoop manifest has no arm64 entry. Delete them from the release if they should
  not stay downloadable.
- There is no Arch package for ARM64. cargo-packager names its recipe `PKGBUILD`
  for every architecture, which would collide with the x86_64 one, and Arch Linux
  itself is x86_64 only.
- Windows ARM64 is cross-compiled because `azure/artifact-signing-action` does
  not support Windows ARM runners.
- The app draws its windows with OpenGL. A Windows-on-ARM device without a native
  OpenGL driver may need Microsoft's OpenCL, OpenGL and Vulkan Compatibility
  Pack. Not yet tried on hardware.

---

## Package managers and the container image

With `dry_run` off, a production Desktop Release with `platforms: all` ends by
running
[`publish-package-managers.yml`](../.github/workflows/publish-package-managers.yml).
It writes the Homebrew cask and the Scoop manifest from the release, checks each
download, and compares the result with `companionintelligence/homebrew-tap` and
`companionintelligence/scoop-bucket`. By default that part is a **dry run** of its
own: the diff is in the run summary and the files are in the `package-manifests`
artifact.

With `publish_packages=true` the run opens a pull request in each of the two
repositories, or updates the one already open, and also builds the container
image from the tag and pushes it to ghcr.io. It never pushes to the default
branch of either repository and merges nothing, so merging the pull requests is
up to you. The branch is `bump/companion-capture-<version>`, so a version has one
pull request. Only a pull request from that branch of the tap or the bucket
itself counts: a fork's pull request from a branch of the same name is ignored.

The cask and the Scoop manifest hold one version each. Publishing an older
version, or a prerelease in place of a stable version, is refused (by semantic
version order, so `alpha.10` is newer than `alpha.9`). A dry run only warns. To
do it on purpose, run the publish workflow by hand with `allow_downgrade=true`.

Publishing is also refused when it would push a new file over commits of the
branch that the workflow did not make, such as a reviewer's fix: what they added
would drop out of the pull request. The run summary names them. To push anyway,
run the publish workflow by hand with `allow_overwrite=true`; the new commit
names them too, and they stay in the branch's history. If their pull request is
already merged or closed, deleting the branch does the same.

Opening the pull requests needs
[`CI_PACKAGE_MANAGERS_TOKEN`](DESKTOP-RELEASE-SECRETS.md#package-managers-token);
without it a publishing run fails. A dry run does not need it, and the container
image needs no secret of its own.

For a release that already exists:

```bash
gh workflow run publish-package-managers.yml -f tag=<tag>                    # dry run
gh workflow run publish-package-managers.yml -f tag=<tag> -f publish=true    # open pull requests
gh workflow run packages.yml --ref <tag> -f publish=true                     # container image
```

A tag runs the copy of `packages.yml` it holds. Tags up to `v0.2.0-alpha.10` have
no `publish` input: leave `-f publish=true` off for them, and note that any manual
run of one builds and pushes the image.

---

## Build installers locally (one-off, no CI)

```bash
cargo install cargo-packager --locked
# macOS: ad-hoc sign so the .app opens without a Developer-ID cert
APPLE_SIGNING_IDENTITY=- cargo packager --release --formats dmg
# Linux / Windows: pick the formats for your OS
cargo packager --release --formats deb,appimage   # Linux
cargo packager --release --formats nsis            # Windows
```

Installer configuration lives in `[package.metadata.packager]` in
[`Cargo.toml`](../Cargo.toml); icons are in `packaging/icons/`.

---

## Troubleshooting

| Error in the run | Cause / fix |
|---|---|
| `Cargo.toml version (X) must match release tag version (Y)` | Bump `version` in `Cargo.toml` to match the tag (including any `-dev.N`) and commit before dispatching. |
| `Non-production desktop releases must use a prerelease tag such as v0.1.0-dev.1` | Add a `-` suffix to the dev tag. |
| `Non-production desktop releases must be marked as prerelease` | Set the `prerelease` input to `true`. |
| `Production desktop releases must run from the matching release tag ref` | Select the **tag** in "Use workflow from" (`gh workflow run release.yml --ref <tag> ...`). |
| `release <tag> has no asset ...` or `latest.json of <tag> has no sha256 for ...` (package managers) | The manifests need the macOS and Windows installers from one run. Run Desktop Release for that tag with `platforms: all` and `dry_run` off. |
| `bump/... has commits this script did not make` (package managers) | Someone else committed to the bump branch. The cask and manifest are generated, so an edit to either survives only if `update-package-manifests.sh` produces it: move it there, on the ref the publish runs from, then run the publish workflow with `allow_overwrite=true`. Merging their pull request first keeps only changes to other files; publishing again after a merged hand edit proposes undoing it. |
| `Production macOS releases require APPLE_*` / `... Azure Artifact Signing secrets` | Configure the signing secrets on the `production` environment, or use `environment: dev` for an unsigned build. |
| macOS won't open the downloaded app | Expected for dev/ad-hoc builds — right-click → **Open** once, or notarize via a production release. |
| The run succeeded but there is no GitHub Release | It was a [dry run](#dry-runs), the default. Run Desktop Release again with `dry_run` unticked (`-f dry_run=false`). |
