#!/usr/bin/env bash
# update-package-manifests.sh against a made-up release, with stand-ins for gh and curl.
set -euo pipefail

SCRIPT="$(cd "$(dirname "$0")/.." && pwd)/update-package-manifests.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

unset GITHUB_ACTIONS
export STUB_RELEASE="$TMP/release"

mkdir -p "$TMP/bin"
cat >"$TMP/bin/gh" <<'GH'
#!/usr/bin/env bash
[[ "$1 $2" == "api repos/companionintelligence/CI-Capture/releases/tags/v1.2.3" ]] || { echo "unexpected gh call: $*" >&2; exit 2; }
cat "$STUB_RELEASE/release.json"
GH
cat >"$TMP/bin/curl" <<'CURL'
#!/usr/bin/env bash
# The two calls the generator makes: fetch latest.json, and HEAD an installer.
set -euo pipefail
head=false out="" url=""
while (($#)); do
  case "$1" in
    -sSIL) head=true ;;
    -o) out="$2"; shift ;;
    https://*) url="$1" ;;
  esac
  shift
done
name="${url##*/}"
if [[ "$head" == true ]]; then
  size="$(jq -r --arg n "$name" '.assets[] | select(.name == $n) | .size' "$STUB_RELEASE/release.json")"
  if [[ -z "$size" ]]; then
    printf 404
  else
    printf 'content-length: %s\r\n' "$size" >"$out"
    printf 200
  fi
else
  cp "$STUB_RELEASE/$name" "$out"
fi
CURL
chmod 755 "$TMP/bin/gh" "$TMP/bin/curl"

ARM_DMG=Companion.Capture_1.2.3_aarch64.dmg
INTEL_DMG=Companion.Capture_1.2.3_x64.dmg
X64=companion-capture_1.2.3_x64-setup.exe
ARM64=companion-capture_1.2.3_arm64-setup.exe

sha() { printf '%064d' "$1"; }

# assets <asset>...: a JSON list of name and number, one per argument, numbered by a fixed table.
assets() {
  local name n
  for name in "$@"; do
    case "$name" in
      "$ARM_DMG") n=1 ;;
      "$INTEL_DMG") n=2 ;;
      "$X64") n=3 ;;
      "$ARM64") n=4 ;;
    esac
    jq -n --arg name "$name" --arg sha "$(sha "$n")" --argjson size "$n" '{name: $name, size: $size, sha256: $sha}'
  done | jq -s .
}

# release "<assets on the release>" "<assets latest.json lists>"
release() {
  rm -rf "$STUB_RELEASE" "$TMP/out"
  mkdir -p "$STUB_RELEASE"
  # shellcheck disable=SC2086 # the lists are asset names without spaces
  assets $1 | jq '{assets: map({name, size, digest: ("sha256:" + .sha256)})}' >"$STUB_RELEASE/release.json"
  # latest.json has the names as cargo-packager wrote them, with the space GitHub turns into a dot.
  # shellcheck disable=SC2086
  assets $2 | jq '{tag: "v1.2.3", environment: "production", assets: map({name: (.name | sub("^Companion\\."; "Companion ")), sha256})}' \
    >"$STUB_RELEASE/latest.json"
}

generate() {
  PATH="$TMP/bin:$PATH" "$SCRIPT" v1.2.3 "$TMP/out" >"$TMP/log" 2>&1
}

fail() {
  echo "FAIL update-package-manifests.sh: $*" >&2
  sed 's/^/    /' "$TMP/log" >&2
  exit 1
}

scoop() { jq -r "$1" "$TMP/out/scoop-bucket/companion-capture.json"; }

every="$ARM_DMG $INTEL_DMG $X64"

release "$every" "$every"
generate || fail "a release without ARM64 should generate"
[[ "$(scoop '.hash')" == "$(sha 3)" && "$(scoop '.architecture')" == null ]] || fail "x64 only: a flat manifest"
grep -q "sha256 \"$(sha 1)\"" "$TMP/out/homebrew-tap/Casks/companion-capture.rb" || fail "the cask has the Apple Silicon hash"
if grep -q warning "$TMP/log"; then fail "x64 only: no warning"; fi

release "$every $ARM64" "$every $ARM64"
generate || fail "a release with ARM64 should generate"
[[ "$(scoop '.architecture."64bit".hash')" == "$(sha 3)" && "$(scoop '.architecture.arm64.hash')" == "$(sha 4)" ]] ||
  fail "ARM64 listed: an entry per architecture"
# shellcheck disable=SC2016 # $version is Scoop's own placeholder
[[ "$(scoop '.autoupdate.architecture.arm64.url')" == *'_$version_arm64-setup.exe#/dl.exe' ]] || fail "ARM64 listed: autoupdate for arm64"

release "$every $ARM64" "$every"
generate || fail "an ARM64 installer left over from an earlier run must not stop the manifests"
[[ "$(scoop '.hash')" == "$(sha 3)" && "$(scoop '.architecture')" == null ]] || fail "ARM64 unlisted: left out"
grep -q "^warning: .*$ARM64" "$TMP/log" || fail "ARM64 unlisted: a warning naming it"
GITHUB_ACTIONS=true generate || fail "the same in Actions"
grep -q "^::warning::.*$ARM64" "$TMP/log" || fail "ARM64 unlisted in Actions: a warning annotation"

release "$every" "$every $ARM64"
if generate; then fail "latest.json lists an installer the release does not have"; fi
grep -q "has no asset $ARM64" "$TMP/log" || fail "listed but missing: says which"
[[ ! -e "$TMP/out" ]] || fail "listed but missing: nothing written"

echo "ok  update-package-manifests.sh"
