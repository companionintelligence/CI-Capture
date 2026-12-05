#!/usr/bin/env bash
# upload-desktop-r2.sh against made-up artifacts, with a stand-in wrangler that keeps what is put.
set -euo pipefail

SCRIPT="$(cd "$(dirname "$0")/.." && pwd)/upload-desktop-r2.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

export STUB_BUCKET="$TMP/bucket"
mkdir -p "$TMP/bin" "$STUB_BUCKET"
cat >"$TMP/bin/wrangler" <<'WRANGLER'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1 $2 $3 $4" == "r2 object put --remote" && "$6" == --file ]] || { echo "unexpected wrangler call: $*" >&2; exit 2; }
mkdir -p "$STUB_BUCKET/$(dirname "$5")"
cp "$7" "$STUB_BUCKET/$5"
WRANGLER
chmod 755 "$TMP/bin/wrangler"

# What cargo-packager leaves in dist/ for Linux x86_64, as the build job uploads it, and one of each of
# the other platforms.
mkdir -p "$TMP/work/artifacts/companion-capture-linux-x64" "$TMP/work/artifacts/companion-capture-macos-arm64"
for file in companion-capture_1.2.3_amd64.deb companion-capture_1.2.3_x86_64.AppImage companion-capture_1.2.3_x86_64.tar.gz PKGBUILD; do
  echo "$file" >"$TMP/work/artifacts/companion-capture-linux-x64/$file"
done
echo dmg >"$TMP/work/artifacts/companion-capture-macos-arm64/Companion Capture_1.2.3_aarch64.dmg"

fail() {
  echo "FAIL upload-desktop-r2.sh: $*" >&2
  sed 's/^/    /' "$TMP/log" >&2
  exit 1
}

(cd "$TMP/work" && PATH="$TMP/bin:$PATH" R2_BUCKET=dl-test R2_PREFIX=applet \
  DOWNLOAD_BASE_URL=https://dl.example.test/ RELEASE_TAG=v1.2.3 "$SCRIPT") >"$TMP/log" 2>&1 || fail "the upload failed"

put="$STUB_BUCKET/dl-test/applet"
for key in linux/deb/x64/companion-capture_1.2.3_amd64.deb linux/appimage/x64/companion-capture_1.2.3_x86_64.AppImage \
  linux/pacman/x64/companion-capture_1.2.3_x86_64.tar.gz linux/pacman/x64/PKGBUILD "macos/arm/Companion Capture_1.2.3_aarch64.dmg"; do
  [[ -f "$put/v1.2.3/$key" ]] || fail "$key was not uploaded"
done

linux() { jq -r ".platforms.\"linux-x86_64\".$1.url" "$put/v1.2.3/manifest.json"; }
base=https://dl.example.test/applet/v1.2.3/linux
[[ "$(linux pacman)" == "$base/pacman/x64/companion-capture_1.2.3_x86_64.tar.gz" ]] || fail "manifest: the Arch tarball"
[[ "$(linux pkgbuild)" == "$base/pacman/x64/PKGBUILD" ]] || fail "manifest: the PKGBUILD"
[[ "$(linux deb)" == "$base/deb/x64/companion-capture_1.2.3_amd64.deb" ]] || fail "manifest: the deb"
[[ "$(linux appimage)" == "$base/appimage/x64/companion-capture_1.2.3_x86_64.AppImage" ]] || fail "manifest: the AppImage"
[[ "$(jq -r .version "$put/latest.json")" == v1.2.3 ]] || fail "latest.json names the release"

echo "ok  upload-desktop-r2.sh"
