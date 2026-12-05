#!/usr/bin/env bash
# Propose Companion Capture's cask and Scoop manifest to companionintelligence/homebrew-tap and
# scoop-bucket. This opens a pull request in each, or updates the one already open. It never pushes
# to a default branch and merges nothing.
#
# Usage: .github/scripts/publish-package-managers.sh <manifest_dir> <tag>
#
# <manifest_dir> is what update-package-manifests.sh wrote. A dry run unless PUBLISH=true: both
# repositories are cloned without credentials, the change is shown and nothing is written. With
# PUBLISH=true, GH_TOKEN needs Contents and Pull requests (read and write) on both. The branch is
# bump/companion-capture-<version>, so a version has one pull request. Only a pull request from that
# branch of the repository itself counts, never one from a fork.
#
# Each file holds one version, so both are compared with the new one before either repository is
# written. An older version, or a prerelease in place of a stable version, is refused unless
# ALLOW_DOWNGRADE=true. So is pushing a new commit over commits of the branch that this script did not
# make, such as a reviewer's fix, since what they added would drop out of the pull request, unless
# ALLOW_OVERWRITE=true. A dry run only says that it would be refused.
#
# Only Companion Capture's two files are written. The tap and the bucket also hold Companion Hub,
# Companion Memory and Agent Sync, which this never touches.
set -euo pipefail

ORG="companionintelligence"
APP="companion-capture"
TARGETS=("homebrew-tap:Casks/companion-capture.rb" "scoop-bucket:companion-capture.json")
MANIFESTS="${1:-}"
TAG="${2:-}"
VERSION="${TAG#v}"
BRANCH="bump/$APP-$VERSION"
PUBLISH="${PUBLISH:-false}"
ALLOW_DOWNGRADE="${ALLOW_DOWNGRADE:-false}"
ALLOW_OVERWRITE="${ALLOW_OVERWRITE:-false}"
BOT_NAME="github-actions[bot]"
BOT_EMAIL="41898282+github-actions[bot]@users.noreply.github.com"
# Every commit made here is the bot's, which is how a later run knows its own.
export GIT_AUTHOR_NAME="$BOT_NAME" GIT_AUTHOR_EMAIL="$BOT_EMAIL"
export GIT_COMMITTER_NAME="$BOT_NAME" GIT_COMMITTER_EMAIL="$BOT_EMAIL"

die() {
  echo "error: $*" >&2
  exit 1
}

# Print a line, and add it to the run summary in Actions.
report() {
  echo "$*"
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    printf '%s\n\n' "$*" >>"$GITHUB_STEP_SUMMARY"
  fi
}

# The version a cask or a Scoop manifest declares; nothing when it declares none.
manifest_version() {
  if [[ "$1" == *.json ]]; then
    jq -r '.version // empty' "$1" 2>/dev/null || true
  else
    awk '$1 == "version" && match($0, /"[^"]*"/) { print substr($0, RSTART + 1, RLENGTH - 2); exit }' "$1"
  fi
}

# True when two copies of a manifest say the same thing: the same JSON laid out differently is no change.
same_manifest() {
  if [[ "$1" == *.json ]]; then
    local a b
    a="$(jq -S . "$1" 2>/dev/null)" && b="$(jq -S . "$2" 2>/dev/null)" && [[ "$a" == "$b" ]]
  else
    cmp -s "$1" "$2"
  fi
}

# Prints -1, 0 or 1 as version $1 is lower than, equal to or higher than $2 by semantic-version
# precedence: 0.2.0-alpha.9 < 0.2.0-alpha.10 < 0.2.0-rc.1 < 0.2.0. Build metadata does not count.
# Fails when either is not a semantic version. In the key, a release ranks above its prereleases, and
# prerelease identifiers compare as jq already orders numbers and strings, which is what semver asks.
semver_compare() {
  jq -rn --arg a "$1" --arg b "$2" '
    def key:
      capture("^(?<core>[0-9]+\\.[0-9]+\\.[0-9]+)(-(?<pre>[0-9A-Za-z-]+(\\.[0-9A-Za-z-]+)*))?(\\+[0-9A-Za-z.-]+)?$")
      | [ (.core | split(".") | map(tonumber)),
          (if .pre == null then [1]
           else [0] + (.pre | split(".") | map(if test("^[0-9]+$") then tonumber else . end))
           end) ];
    [$a, $b] | map(key)
    | if length != 2 then error("not a semantic version")
      elif .[0] < .[1] then -1
      elif .[0] > .[1] then 1
      else 0
      end' 2>/dev/null
}

# Why putting version $2 where version $1 is needs ALLOW_DOWNGRADE; nothing when it does not.
downgrade_reason() {
  local current="$1" new="$2" order
  if ! order="$(semver_compare "$new" "$current")" || [[ -z "$order" ]]; then
    echo "its version '$current' cannot be compared with $new"
  elif [[ "$order" == "-1" ]]; then
    echo "$new is older than $current"
  elif [[ "${new%%+*}" == *-* && "${current%%+*}" != *-* ]]; then
    echo "$new is a prerelease and would replace the stable $current"
  fi
}

git_remote() {
  git -c credential.helper= "$@"
}

# True when $BRANCH of the clone $1 already holds the new file $3 at path $2, and the default branch's
# copy has not changed since the branch left it. Anything else needs a new commit.
branch_is_current() {
  local clone="$1" path="$2" new="$3" held fork
  held="$WORK/held.${path##*.}"
  git -C "$clone" show "origin/$BRANCH:$path" >"$held" 2>/dev/null || return 1
  same_manifest "$held" "$new" || return 1
  fork="$(git -C "$clone" merge-base HEAD "origin/$BRANCH")" || return 1
  [[ "$(git -C "$clone" rev-parse --verify --quiet "$fork:$path" || true)" == \
    "$(git -C "$clone" rev-parse --verify --quiet "HEAD:$path" || true)" ]]
}

# The commits of $BRANCH in the clone $1 that this script did not make, newest first, one
# "<short sha> <subject>" per line; a new commit holding the default branch's files plus ours would
# drop what they did from the pull request. Ours are the bot's, as author and committer, titled
# "$APP $VERSION". Reading down the branch stops at the newest of ours: it went on top of anything
# else below it only with ALLOW_OVERWRITE.
foreign_commits() {
  git -C "$1" log --first-parent --format='%h%x09%ae%x09%ce%x09%s' "HEAD..origin/$BRANCH" |
    awk -F '\t' -v bot="$BOT_EMAIL" -v title="$APP $VERSION" '
      $2 == bot && $3 == bot && $4 == title { ours = 1 }
      !ours { print $1 " " $4 }'
}

# Commit what is staged on the default branch of repository $1 to $BRANCH and push it, never by force.
# A branch that is already there gets a commit on top, holding the default branch's files plus ours.
push_branch() {
  local repo="$1" clone="$WORK/$1" tree commit
  local parents=(-p HEAD) message=(-m "$APP $VERSION")
  if git -C "$clone" rev-parse --verify --quiet "origin/$BRANCH" >/dev/null; then
    parents=(-p "origin/$BRANCH" -p HEAD)
  fi
  if [[ -f "$WORK/overwritten-$repo" ]]; then
    message+=(-m "Pushed with allow_overwrite over:" -m "$(cat "$WORK/overwritten-$repo")")
  fi
  tree="$(git -C "$clone" write-tree)"
  commit="$(git -C "$clone" commit-tree "$tree" "${parents[@]}" "${message[@]}")"
  git_remote -C "$clone" push --quiet origin "$commit:refs/heads/$BRANCH" ||
    die "could not push $BRANCH to $ORG/$repo. Run again."
}

pull_request_body() {
  local repo="$1" path="$2"
  cat <<EOF
\`$path\` for Companion Capture $VERSION, generated from the [$TAG release](https://github.com/$ORG/CI-Capture/releases/tag/$TAG) by the package-manager workflow of CI-Capture. Merging publishes it.
EOF
  if [[ -n "${GITHUB_RUN_ID:-}" ]]; then
    printf '\nRun: %s/%s/actions/runs/%s\n' "$GITHUB_SERVER_URL" "$GITHUB_REPOSITORY" "$GITHUB_RUN_ID"
  fi
  if [[ -f "$WORK/refused-$repo" ]]; then
    printf '\nOpened with allow_downgrade: %s.\n' "$(cat "$WORK/refused-$repo")"
  fi
  if [[ -f "$WORK/overwritten-$repo" ]]; then
    printf '\nPushed with allow_overwrite over these commits of the branch:\n\n%s\n' "$(sed 's/^/- /' "$WORK/overwritten-$repo")"
  fi
}

# The URL of the open pull request into branch $2 of repository $1 from that repository's own $BRANCH;
# nothing when there is none. Anyone can fork these repositories and propose a branch of the same name,
# which `gh pr list --head` would return too, so the head repository is checked.
open_pull_request() {
  gh api --method GET "repos/$ORG/$1/pulls" -f head="$ORG:$BRANCH" -f base="$2" -f state=open |
    jq -r --arg repo "$ORG/$1" --arg branch "$BRANCH" --arg base "$2" '
      [ .[]
        | select((.head.repo.full_name // "" | ascii_downcase) == $repo
                 and .head.ref == $branch and .base.ref == $base)
        | .html_url ][0] // empty'
}

# Open the pull request for $BRANCH in repository $1, or name the one already open.
ensure_pull_request() {
  local repo="$1" path="$2" base url
  base="$(git -C "$WORK/$repo" symbolic-ref --short HEAD)"
  url="$(open_pull_request "$repo" "$base")" ||
    die "could not list the pull requests of $ORG/$repo. Run again."
  if [[ -n "$url" ]]; then
    report "$ORG/$repo: $url proposes $path for $TAG."
    return
  fi
  url="$(gh pr create --repo "$ORG/$repo" --base "$base" --head "$BRANCH" --title "$APP $VERSION" \
    --body "$(pull_request_body "$repo" "$path")")" ||
    die "$ORG/$repo: $BRANCH is pushed but no pull request was opened. GH_TOKEN needs Pull requests read and write; run again once it has."
  report "$ORG/$repo: opened $url for $path."
}

[[ -n "$MANIFESTS" && -n "$TAG" ]] || die "usage: $0 <manifest_dir> <tag>"
for target in "${TARGETS[@]}"; do
  file="$MANIFESTS/${target%%:*}/${target#*:}"
  [[ -f "$file" ]] || die "$file is missing: run update-package-manifests.sh first. Nothing was published."
  [[ "$(manifest_version "$file")" == "$VERSION" ]] || die "$file is not for $TAG. Nothing was published."
done

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
export GIT_TERMINAL_PROMPT=0

if [[ "$PUBLISH" == "true" ]]; then
  [[ -n "${GH_TOKEN:-}" ]] || die "PUBLISH=true needs GH_TOKEN (the CI_PACKAGE_MANAGERS_TOKEN secret)"
  command -v gh >/dev/null || die "gh is required"
  # Check both before writing to either.
  for target in "${TARGETS[@]}"; do
    repo="${target%%:*}"
    [[ "$(gh api "repos/$ORG/$repo" --jq '.permissions.push // false')" == "true" ]] ||
      die "GH_TOKEN cannot push to $ORG/$repo; it needs Contents and Pull requests read and write on homebrew-tap and scoop-bucket"
  done
  # git asks this helper for the credentials, so the token never lands in a URL or a repository's config.
  cat >"$WORK/askpass" <<'SH'
#!/bin/sh
case "$1" in
  Username*) echo x-access-token ;;
  *) printf '%s\n' "$GH_TOKEN" ;;
esac
SH
  chmod 700 "$WORK/askpass"
  export GIT_ASKPASS="$WORK/askpass"
fi

# Look at both repositories first, so that a refusal leaves both untouched.
changed=()
refused=() # why this run needs an override, a line each
downgrade=false
overwrite=false
for target in "${TARGETS[@]}"; do
  repo="${target%%:*}"
  path="${target#*:}"
  clone="$WORK/$repo"
  git_remote clone --quiet "https://github.com/$ORG/$repo.git" "$clone"
  if [[ -f "$clone/$path" ]]; then
    if same_manifest "$clone/$path" "$MANIFESTS/$repo/$path"; then
      report "$ORG/$repo: $path already matches $TAG."
      continue
    fi
    reason="$(downgrade_reason "$(manifest_version "$clone/$path")" "$VERSION")"
    if [[ -n "$reason" ]]; then
      downgrade=true
      refused+=("$ORG/$repo $path: $reason")
      echo "$reason" >"$WORK/refused-$repo"
    fi
  fi
  if git -C "$clone" rev-parse --verify --quiet "origin/$BRANCH" >/dev/null &&
    ! branch_is_current "$clone" "$path" "$MANIFESTS/$repo/$path"; then
    commits="$(foreign_commits "$clone")"
    if [[ -n "$commits" ]]; then
      overwrite=true
      refused+=("$ORG/$repo: $BRANCH has commits this script did not make, and pushing $path would drop what they added from the pull request: $(awk 'NR > 1 { printf "; " } { printf "%s", $0 }' <<<"$commits")")
      echo "$commits" >"$WORK/overwritten-$repo"
    fi
  fi
  changed+=("$target")
done

# The overrides this run needs and was not given.
missing=""
if [[ "$downgrade" == "true" && "$ALLOW_DOWNGRADE" != "true" ]]; then
  missing="allow_downgrade"
fi
if [[ "$overwrite" == "true" && "$ALLOW_OVERWRITE" != "true" ]]; then
  missing="${missing:+$missing and }allow_overwrite"
fi

if [[ ${#refused[@]} -gt 0 ]]; then
  for line in "${refused[@]}"; do
    report "$line."
  done
  if [[ -z "$missing" ]]; then
    report "Every override this needs is on, so it goes ahead."
  elif [[ "$PUBLISH" == "true" ]]; then
    die "refused, and nothing was published. Set $missing to publish $TAG anyway."
  else
    report "Dry run: publishing $TAG would be refused without $missing."
    if [[ -n "${GITHUB_ACTIONS:-}" ]]; then
      echo "::warning::Publishing $TAG would be refused without $missing: ${refused[0]}."
    fi
  fi
fi

for target in ${changed[@]+"${changed[@]}"}; do
  repo="${target%%:*}"
  path="${target#*:}"
  clone="$WORK/$repo"
  # Staged on the default branch: what the pull request will change.
  mkdir -p "$(dirname "$clone/$path")"
  cp "$MANIFESTS/$repo/$path" "$clone/$path"
  git -C "$clone" add -- "$path"
  git -C "$clone" --no-pager diff --cached
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    {
      echo "### $ORG/$repo"
      echo '```diff'
      git -C "$clone" --no-pager diff --cached
      echo '```'
    } >>"$GITHUB_STEP_SUMMARY"
  fi

  if [[ "$PUBLISH" != "true" ]]; then
    next=" Publishing would open or update a pull request from $BRANCH."
    if [[ -n "$missing" ]]; then
      next=""
    fi
    report "Dry run: $ORG/$repo was not changed.$next"
    continue
  fi

  if ! branch_is_current "$clone" "$path" "$MANIFESTS/$repo/$path"; then
    push_branch "$repo"
    report "$ORG/$repo: pushed $path to the $BRANCH branch."
  fi
  ensure_pull_request "$repo" "$path"
done
