#!/usr/bin/env bash
# Write the Homebrew cask and the Scoop manifest for a published Companion Capture release.
#
# Usage: .github/scripts/update-package-manifests.sh <tag> [out_dir]
#   e.g. .github/scripts/update-package-manifests.sh v0.2.0-alpha.10 package-manifests
#
# The counterpart of Companion-Hub's distribution/scripts/update-package-manifests.sh. The manifests
# install from the GitHub Release, as the ones in the tap and the bucket already do. Each sha256 comes
# from the release's latest.json and has to match the digest GitHub computed for the uploaded asset, and
# each URL has to answer 200 without credentials with the asset's size. Nothing is written unless all of
# that holds.
#
# Writes <out_dir>/homebrew-tap/Casks/companion-capture.rb and <out_dir>/scoop-bucket/companion-capture.json.
# The Scoop manifest gains an arm64 installer when latest.json lists one, which is when the run that
# wrote latest.json had publish_arm64 on.
# Needs gh (GH_TOKEN in Actions, or a signed-in gh), curl and jq.
set -euo pipefail

REPO="companionintelligence/CI-Capture"
TAG="${1:-}"
OUT="${2:-package-manifests}"

die() {
  echo "error: $*" >&2
  exit 1
}

warn() {
  if [[ -n "${GITHUB_ACTIONS:-}" ]]; then
    echo "::warning::$*"
  else
    echo "warning: $*" >&2
  fi
}

[[ -n "$TAG" ]] || die "usage: $0 <tag> [out_dir]   e.g. v0.2.0-alpha.10"
[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+([-.+][0-9A-Za-z.-]+)?$ ]] || die "not a release tag: $TAG"
VERSION="${TAG#v}"

for tool in gh curl jq; do
  command -v "$tool" >/dev/null || die "$tool is required"
done

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

DOWNLOAD="https://github.com/$REPO/releases/download/$TAG"
RELEASE="$WORK/release.json"
LATEST="$WORK/latest.json"

gh api "repos/$REPO/releases/tags/$TAG" >"$RELEASE" || die "$REPO has no published release $TAG"
curl -fsSL --retry 3 --retry-delay 5 "$DOWNLOAD/latest.json" -o "$LATEST" || die "release $TAG has no latest.json"

[[ "$(jq -r '.tag' "$LATEST")" == "$TAG" ]] || die "latest.json of $TAG describes $(jq -r '.tag' "$LATEST")"
environment="$(jq -r '.environment' "$LATEST")"
[[ "$environment" == "production" ]] || die "$TAG is a '$environment' build; only production releases go to the package managers"

has_asset() {
  jq -e --arg n "$1" 'any(.assets[]; .name == $n)' "$RELEASE" >/dev/null
}

# The sha256 latest.json gives an asset; nothing when it does not list it. latest.json keeps the names
# cargo-packager wrote; GitHub serves a space in an asset name as a dot.
listed_sha() {
  jq -r --arg n "$1" '.assets[] | select((.name | gsub(" "; ".")) == $n) | .sha256' "$LATEST"
}

# Check one installer and print its sha256. Progress goes to stderr, so the hash is all of stdout.
installer_sha() {
  local name="$1" size digest listed status length
  has_asset "$name" || die "release $TAG has no asset $name"
  size="$(jq -r --arg n "$name" '.assets[] | select(.name == $n) | .size' "$RELEASE")"
  digest="$(jq -r --arg n "$name" '.assets[] | select(.name == $n) | .digest // empty' "$RELEASE")"
  listed="$(listed_sha "$name")"
  [[ "$listed" =~ ^[0-9a-f]{64}$ ]] || die "latest.json of $TAG has no sha256 for $name; did its last release run build every platform?"
  [[ -z "$digest" || "$digest" == "sha256:$listed" ]] || die "$name: GitHub has $digest, latest.json has sha256:$listed"
  # No token here: this is the request brew and scoop will make.
  status="$(curl -sSIL --retry 3 --retry-delay 5 -o "$WORK/headers" -w '%{http_code}' "$DOWNLOAD/$name")"
  [[ "$status" == "200" ]] || die "HEAD $DOWNLOAD/$name answered $status, not 200"
  length="$(tr -d '\r' <"$WORK/headers" | awk 'tolower($1) == "content-length:" { n = $2 } END { print n }')"
  [[ -z "$length" || "$length" == "$size" ]] || die "$DOWNLOAD/$name is $length bytes; the release lists $size"
  echo "  ok  $name" >&2
  echo "$listed"
}

echo "Checking the installers of $TAG ..." >&2
SHA_ARM_DMG="$(installer_sha "Companion.Capture_${VERSION}_aarch64.dmg")"
SHA_INTEL_DMG="$(installer_sha "Companion.Capture_${VERSION}_x64.dmg")"
SHA_X64_SETUP="$(installer_sha "companion-capture_${VERSION}_x64-setup.exe")"
# A release can hold an ARM64 installer that latest.json does not list: an earlier run attached it with
# publish_arm64, and the run that rewrote latest.json did not build it. It is left out.
ARM64_SETUP="companion-capture_${VERSION}_arm64-setup.exe"
SHA_ARM64_SETUP=""
if [[ -n "$(listed_sha "$ARM64_SETUP")" ]]; then
  SHA_ARM64_SETUP="$(installer_sha "$ARM64_SETUP")"
elif has_asset "$ARM64_SETUP"; then
  warn "release $TAG holds $ARM64_SETUP, which its latest.json does not list, so the Scoop manifest has no arm64 installer"
fi

# The quoted heredoc keeps Ruby's #{version}; the @...@ placeholders are filled in below.
cat >"$WORK/cask.template" <<'RUBY'
# Homebrew Cask for Companion Capture (tray capture client for CI-Server)
cask "companion-capture" do
  version "@VERSION@"

  on_arm do
    sha256 "@SHA_ARM_DMG@"

    url "https://github.com/companionintelligence/CI-Capture/releases/download/v#{version}/Companion.Capture_#{version}_aarch64.dmg"
  end
  on_intel do
    sha256 "@SHA_INTEL_DMG@"

    url "https://github.com/companionintelligence/CI-Capture/releases/download/v#{version}/Companion.Capture_#{version}_x64.dmg"
  end

  name "Companion Capture"
  desc "Menu-bar capture client that sends screenshots and files to your own Companion Memory"
  homepage "https://ci.computer/download"

  depends_on :macos

  app "Companion Capture.app"

  zap trash: [
    "~/Library/Application Support/com.compint.CompanionCapture",
    "~/Library/Caches/com.compint.CompanionCapture",
    "~/Library/Preferences/com.compint.CompanionCapture.plist",
  ]
end
RUBY
sed -e "s|@VERSION@|$VERSION|g" \
  -e "s|@SHA_ARM_DMG@|$SHA_ARM_DMG|g" \
  -e "s|@SHA_INTEL_DMG@|$SHA_INTEL_DMG|g" \
  "$WORK/cask.template" >"$WORK/companion-capture.rb"

# In autoupdate, Scoop replaces the literal text $version, so "$version_x64" becomes "<new version>_x64".
cat >"$WORK/scoop.jq" <<'JQ'
def releases: "https://github.com/companionintelligence/CI-Capture/releases";
def setup($v; $arch): "\(releases)/download/v\($v)/companion-capture_\($v)_\($arch)-setup.exe#/dl.exe";
{
  version: $version,
  description: "Tray capture client that sends screenshots and files to your own Companion Memory",
  homepage: "https://ci.computer/download",
  license: {identifier: "PolyForm-Noncommercial-1.0.0", url: "https://polyformproject.org/licenses/noncommercial/1.0.0"}
}
+ (if $arm64 == "" then
     {url: setup($version; "x64"), hash: $x64}
   else
     {architecture: {"64bit": {url: setup($version; "x64"), hash: $x64}, arm64: {url: setup($version; "arm64"), hash: $arm64}}}
   end)
+ {
  innosetup: false,
  installer: {file: "dl.exe", args: ["/S"]},
  uninstaller: {script: "Write-Host 'Use Windows Settings > Apps to uninstall Companion Capture if the silent uninstall does not complete.'"},
  checkver: {url: releases, regex: "tag/v([\\d.]+(?:-alpha\\.\\d+)?)"},
  autoupdate: (if $arm64 == "" then
      {url: setup("$version"; "x64")}
    else
      {architecture: {"64bit": {url: setup("$version"; "x64")}, arm64: {url: setup("$version"; "arm64")}}}
    end)
}
JQ
jq -n --arg version "$VERSION" --arg x64 "$SHA_X64_SETUP" --arg arm64 "$SHA_ARM64_SETUP" \
  -f "$WORK/scoop.jq" >"$WORK/companion-capture.json"

if command -v ruby >/dev/null; then
  ruby -c "$WORK/companion-capture.rb" >/dev/null || die "the generated cask is not valid Ruby"
fi

mkdir -p "$OUT/homebrew-tap/Casks" "$OUT/scoop-bucket"
cp "$WORK/companion-capture.rb" "$OUT/homebrew-tap/Casks/companion-capture.rb"
cp "$WORK/companion-capture.json" "$OUT/scoop-bucket/companion-capture.json"

echo "Wrote:" >&2
echo "  $OUT/homebrew-tap/Casks/companion-capture.rb" >&2
echo "  $OUT/scoop-bucket/companion-capture.json" >&2
