#!/usr/bin/env bash
# publish-package-managers.sh against local copies of the tap and the bucket, with a stand-in gh.
# Nothing leaves this machine: git may only use the file protocol.
set -euo pipefail

SCRIPT="$(cd "$(dirname "$0")/.." && pwd)/publish-package-managers.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

unset GITHUB_STEP_SUMMARY GITHUB_ACTIONS GITHUB_RUN_ID GH_TOKEN PUBLISH ALLOW_DOWNGRADE ALLOW_OVERWRITE
unset GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL
export GIT_CONFIG_GLOBAL="$TMP/gitconfig" GIT_CONFIG_NOSYSTEM=1 GIT_ALLOW_PROTOCOL=file
export GH_STUB_DIR="$TMP/pulls" GH_STUB_FORKS="$TMP/forks"
git config --global user.name test
git config --global user.email test@users.noreply.github.com
git config --global init.defaultBranch main
git config --global url."file://$TMP/remote/".insteadOf https://github.com/companionintelligence/

mkdir -p "$TMP/bin"
cat >"$TMP/bin/gh" <<'SH'
#!/usr/bin/env bash
# The gh calls the publisher makes. An open pull request from a branch of the repository itself is a
# file in $GH_STUB_DIR (URL, base, head, title, body); one from a fork is a file in $GH_STUB_FORKS
# (URL, head repository, head, base). Listing answers as GitHub does: `gh pr list --head` matches the
# branch name alone, forks included; the REST head filter matches owner:branch.
set -euo pipefail
option() {
  local name="$1"
  shift
  while (($# > 1)); do
    if [[ "$1" == "$name" ]]; then
      printf '%s\n' "$2"
      return
    fi
    shift
  done
}
# The value of -f <name>=<value>.
field() {
  local name="$1"
  shift
  while (($# > 1)); do
    if [[ "$1" == -f && "$2" == "$name="* ]]; then
      printf '%s\n' "${2#*=}"
      return
    fi
    shift
  done
}
# The open pull requests on repository $1 (owner/name), forks' first: GitHub lists the newest first.
pulls_on() {
  local name="${1##*/}" file
  {
    for file in "$GH_STUB_FORKS/$name".*; do
      [[ ! -f "$file" ]] ||
        jq -Rn '[inputs] | {html_url: .[0], head: {repo: {full_name: .[1]}, ref: .[2]}, base: {ref: .[3]}}' "$file"
    done
    for file in "$GH_STUB_DIR/$name".*; do
      [[ ! -f "$file" ]] ||
        jq -Rn --arg repo "$1" '[inputs] | {html_url: .[0], head: {repo: {full_name: $repo}, ref: .[2]}, base: {ref: .[1]}}' "$file"
    done
  } | jq -s .
}
case "$1 $2" in
  "api repos/"*) echo "${GH_STUB_PUSH:-true}" ;;
  "api --method")
    [[ "$3 $4" == "GET repos/"*/pulls ]] || { echo "unexpected gh call: $*" >&2; exit 2; }
    repo="${4#repos/}"
    # GH_STUB_UNFILTERED: an answer that lists every pull request, whatever head was asked for.
    pulls_on "${repo%/pulls}" |
      jq --arg head "$(field head "$@")" --arg base "$(field base "$@")" --arg all "${GH_STUB_UNFILTERED:-}" \
        'map(select(.base.ref == $base and ($all == "true" or "\(.head.repo.full_name | split("/")[0]):\(.head.ref)" == $head)))'
    ;;
  "pr list")
    repo="$(option --repo "$@")"
    pulls_on "$repo" |
      jq --arg repo "$repo" --arg head "$(option --head "$@")" --arg base "$(option --base "$@")" \
        'map(select(.head.ref == $head and .base.ref == $base) | {url: .html_url, isCrossRepository: (.head.repo.full_name != $repo)})' |
      jq -r "$(option --jq "$@")"
    ;;
  "pr create")
    repo="$(option --repo "$@")"
    head="$(option --head "$@")"
    pull="$GH_STUB_DIR/${repo##*/}.${head##*/}"
    if [[ "${GH_STUB_NO_PR:-}" == true ]]; then
      echo "Resource not accessible by personal access token" >&2
      exit 1
    fi
    if [[ -f "$pull" ]]; then
      echo "a pull request for $head already exists" >&2
      exit 1
    fi
    {
      echo "https://github.com/$repo/pull/1"
      option --base "$@"
      echo "$head"
      option --title "$@"
      option --body "$@"
    } >"$pull"
    head -n 1 "$pull"
    ;;
  *) echo "unexpected gh call: $*" >&2; exit 2 ;;
esac
SH
chmod 755 "$TMP/bin/gh"

CASK=Casks/companion-capture.rb
SCOOP=companion-capture.json

# manifests <dir> <version> [build]: the two files update-package-manifests.sh would write.
manifests() {
  mkdir -p "$1/homebrew-tap/Casks" "$1/scoop-bucket"
  printf 'cask "companion-capture" do\n  version "%s"\n  # build %s\nend\n' "$2" "${3:-1}" >"$1/homebrew-tap/$CASK"
  jq -n --arg v "$2" --arg b "${3:-1}" '{version: $v, hash: $b}' >"$1/scoop-bucket/$SCOOP"
}

# remotes <tap version> <bucket version>: fresh copies of both repositories holding those versions.
remotes() {
  local repo
  rm -rf "$TMP/remote" "$TMP/seed" "$GH_STUB_DIR" "$GH_STUB_FORKS"
  mkdir -p "$GH_STUB_DIR" "$GH_STUB_FORKS"
  manifests "$TMP/seed/new" "$1"
  jq -n --arg v "$2" '{version: $v, hash: "1"}' >"$TMP/seed/new/scoop-bucket/$SCOOP"
  for repo in homebrew-tap scoop-bucket; do
    git init --quiet --bare "$TMP/remote/$repo.git"
    git clone --quiet "file://$TMP/remote/$repo.git" "$TMP/seed/$repo" 2>/dev/null
    cp -R "$TMP/seed/new/$repo/." "$TMP/seed/$repo/"
    echo "another app" >"$TMP/seed/$repo/other-app.txt"
    git -C "$TMP/seed/$repo" add -A
    git -C "$TMP/seed/$repo" commit --quiet -m seed
    git -C "$TMP/seed/$repo" push --quiet origin HEAD:main
  done
}

# run <version> [NAME=value ...]: run the publisher for that version; sets STATUS and OUTPUT.
run() {
  local version="$1"
  shift
  rm -rf "$TMP/manifests"
  manifests "$TMP/manifests" "$version" "${BUILD:-1}"
  STATUS=0
  OUTPUT="$(env PATH="$TMP/bin:$PATH" "$@" bash "$SCRIPT" "$TMP/manifests" "v$version" 2>&1)" || STATUS=$?
}

publish() {
  run "$1" PUBLISH=true GH_TOKEN=test "${@:2}"
}

fail() {
  printf 'FAIL: %s\n--- last output (exit %s):\n%s\n' "$1" "${STATUS:-}" "${OUTPUT:-}" >&2
  exit 1
}

says() { grep -qF -- "$1" <<<"$OUTPUT"; }
remote() { git -C "$TMP/remote/$1.git" "${@:2}"; }
tip() { remote "$1" rev-parse --verify --quiet "refs/heads/$2" || echo none; }
tips() { remote homebrew-tap show-ref --heads; remote scoop-bucket show-ref --heads; }
mains() { echo "$(tip homebrew-tap main) $(tip scoop-bucket main)"; }
pulls() { find "$GH_STUB_DIR" -type f | wc -l | tr -d ' '; }
# What a pull request from <branch> would change in <repo>.
proposes() { remote "$1" diff --name-only "main...$2"; }

# Commit a file to a repository's default branch, as another app or a merge would.
commit_to_main() { # <repo> <path> <content>
  git -C "$TMP/seed/$1" pull --quiet origin main
  printf '%s\n' "$3" >"$TMP/seed/$1/$2"
  git -C "$TMP/seed/$1" add -A
  git -C "$TMP/seed/$1" commit --quiet -m "change $2"
  git -C "$TMP/seed/$1" push --quiet origin HEAD:main
}

# A dry run writes nothing.
remotes 0.2.0-alpha.10 0.2.0-alpha.10
before="$(tips)"
run 0.2.0-alpha.11
[[ $STATUS == 0 && "$(tips)" == "$before" && "$(pulls)" == 0 ]] || fail "a dry run wrote something"
says "Publishing would open or update a pull request" || fail "a dry run does not say what publishing would do"

# Publishing opens a pull request in each repository and leaves the default branches alone.
new=bump/companion-capture-0.2.0-alpha.11
before="$(mains)"
publish 0.2.0-alpha.11
[[ $STATUS == 0 && "$(mains)" == "$before" ]] || fail "publishing failed or pushed a default branch"
[[ "$(proposes homebrew-tap $new)" == "$CASK" ]] || fail "the tap's pull request is not just the cask"
[[ "$(proposes scoop-bucket $new)" == "$SCOOP" ]] || fail "the bucket's pull request is not just the manifest"
[[ "$(pulls)" == 2 ]] || fail "expected one pull request in each repository"
grep -qF "releases/tag/v0.2.0-alpha.11" "$GH_STUB_DIR"/homebrew-tap.* || fail "the pull request does not name the release"
grep -qx "main" "$GH_STUB_DIR"/scoop-bucket.* || fail "the pull request is not against the default branch"

# Running again changes nothing, even after other apps have moved the default branch.
before="$(tip homebrew-tap $new) $(tip scoop-bucket $new)"
commit_to_main homebrew-tap other-app.txt "a new release of another app"
publish 0.2.0-alpha.11
[[ $STATUS == 0 && "$(tip homebrew-tap $new) $(tip scoop-bucket $new)" == "$before" && "$(pulls)" == 2 ]] ||
  fail "a second run changed something"

# A rebuilt release updates the same pull request, with a commit on top rather than a forced push.
old="$(tip homebrew-tap $new)"
BUILD=2 publish 0.2.0-alpha.11
[[ $STATUS == 0 && "$(pulls)" == 2 ]] || fail "updating the pull request failed"
remote homebrew-tap merge-base --is-ancestor "$old" "$new" || fail "the branch was rewritten"
remote homebrew-tap show "$new:$CASK" | grep -q "build 2" || fail "the branch does not hold the new cask"
[[ "$(proposes homebrew-tap $new)" == "$CASK" ]] || fail "the updated pull request changes more than the cask"

# After a squash merge the branch is behind; proposing the version again still changes only the cask.
commit_to_main homebrew-tap "$CASK" "$(remote homebrew-tap show "$new:$CASK")"
rm "$GH_STUB_DIR"/homebrew-tap.*
old="$(tip homebrew-tap $new)"
BUILD=3 publish 0.2.0-alpha.11
[[ $STATUS == 0 && "$(pulls)" == 2 ]] || fail "proposing again after a merge failed"
remote homebrew-tap merge-base --is-ancestor "$old" "$new" || fail "the merged branch was rewritten"
remote homebrew-tap merge-tree --write-tree main "$new" >/dev/null || fail "the new pull request would conflict"
[[ "$(proposes homebrew-tap $new)" == "$CASK" ]] || fail "the new pull request changes more than the cask"

# A token that may push but not open pull requests fails, and a later run finishes the job.
remotes 0.2.0 0.2.0
publish 0.2.1 GH_STUB_NO_PR=true
[[ $STATUS != 0 && "$(pulls)" == 0 ]] || fail "a refused pull request was not reported"
says "Pull requests read and write" || fail "the failure does not say what the token needs"
old="$(tip homebrew-tap bump/companion-capture-0.2.1)"
publish 0.2.1
[[ $STATUS == 0 && "$(pulls)" == 2 && "$(tip homebrew-tap bump/companion-capture-0.2.1)" == "$old" ]] ||
  fail "the next run did not open the missing pull requests"

# An older version is refused, and neither repository is written, even when only one of them is ahead.
remotes 0.2.0-alpha.10 0.2.0-alpha.8
before="$(tips)"
publish 0.2.0-alpha.9
[[ $STATUS != 0 && "$(tips)" == "$before" && "$(pulls)" == 0 ]] || fail "an older version was not refused for both repositories"
says "0.2.0-alpha.9 is older than 0.2.0-alpha.10" || fail "the refusal does not say why"

# A dry run reports the refusal without failing.
run 0.2.0-alpha.9
[[ $STATUS == 0 && "$(tips)" == "$before" ]] || fail "a dry run of an older version failed or wrote"
says "would be refused" || fail "a dry run does not say publishing would be refused"
if says "would open or update"; then fail "a refused dry run still says publishing would open pull requests"; fi

# allow_downgrade proposes it anyway, and the pull request says so.
publish 0.2.0-alpha.9 ALLOW_DOWNGRADE=true
[[ $STATUS == 0 && "$(pulls)" == 2 ]] || fail "allow_downgrade did not open the pull requests"
grep -qF "allow_downgrade: 0.2.0-alpha.9 is older than 0.2.0-alpha.10" "$GH_STUB_DIR"/homebrew-tap.* ||
  fail "the pull request does not warn about the downgrade"

# A prerelease does not replace a stable version.
remotes 0.2.0 0.2.0
before="$(tips)"
publish 0.3.0-alpha.1
[[ $STATUS != 0 && "$(tips)" == "$before" ]] || fail "a prerelease replaced a stable version"
says "is a prerelease and would replace the stable 0.2.0" || fail "the refusal does not name the prerelease"

# Version order, as semantic versioning has it. Each line: published, offered, expected answer.
while read -r current offered expected; do
  remotes "$current" "$current"
  run "$offered"
  answer=accepted
  if says "would be refused"; then answer=refused; fi
  [[ $STATUS == 0 && $answer == "$expected" ]] || fail "from $current, $offered should be $expected"
done <<'ORDER'
0.2.0-alpha.9 0.2.0-alpha.10 accepted
0.2.0-alpha.10 0.2.0-alpha.9 refused
0.2.0-alpha.10 0.2.0-beta.1 accepted
0.2.0-beta.11 0.2.0-rc.1 accepted
0.2.0-rc.1 0.2.0 accepted
0.2.0 0.2.0-rc.2 refused
0.2.0-alpha 0.2.0-alpha.1 accepted
0.2.0-alpha.1 0.2.0-alpha refused
1.0.0-alpha.beta 1.0.0-alpha.1 refused
0.2.0 0.2.1 accepted
0.9.0 0.10.0 accepted
0.10.0 0.9.0 refused
0.2.0 0.3.0-alpha.1 refused
0.2.0 0.2.0+build.2 accepted
ORDER

# A token that cannot push stops the run before anything is written.
remotes 0.2.0 0.2.0
before="$(tips)"
publish 0.2.1 GH_STUB_PUSH=false
[[ $STATUS != 0 && "$(tips)" == "$before" && "$(pulls)" == 0 ]] || fail "a token without push permission was not refused"

# fork_pull_request <repo> <branch>: someone's pull request on <repo> from their fork's <branch>.
fork_pull_request() {
  printf '%s\n' "https://github.com/companionintelligence/$1/pull/99" "outsider/$1" "$2" main >"$GH_STUB_FORKS/$1.99"
}

# The bump branch's name is predictable and both repositories can be forked. An outsider's pull request
# from a branch of that name is not ours: the publisher opens its own and never reports theirs. That
# holds whether or not the listing itself leaves the fork out.
tap_pull=https://github.com/companionintelligence/homebrew-tap/pull/1
bucket_pull=https://github.com/companionintelligence/scoop-bucket/pull/1
for unfiltered in false true; do
  remotes 0.2.0 0.2.0
  fork_pull_request homebrew-tap bump/companion-capture-0.2.1
  fork_pull_request scoop-bucket bump/companion-capture-0.2.1
  publish 0.2.1 GH_STUB_UNFILTERED=$unfiltered
  [[ $STATUS == 0 && "$(pulls)" == 2 ]] || fail "a fork's pull request stood in for ours (unfiltered $unfiltered)"
  for pull in "$tap_pull" "$bucket_pull"; do
    says "opened $pull " || fail "our own pull request $pull is not reported"
  done
  if says /pull/99; then fail "a fork's pull request was reported"; fi
  publish 0.2.1 GH_STUB_UNFILTERED=$unfiltered
  [[ $STATUS == 0 && "$(pulls)" == 2 ]] || fail "a second run beside a fork's pull request failed"
  for pull in "$tap_pull" "$bucket_pull"; do
    says "$pull proposes" || fail "the second run does not name our pull request $pull"
  done
  if says /pull/99; then fail "the second run reported a fork's pull request"; fi
done

# Nor does our own pull request for another version count as this one's.
publish 0.2.2 GH_STUB_UNFILTERED=true
[[ $STATUS == 0 && "$(pulls)" == 4 ]] || fail "another version's pull request stood in for this one"

# commit_to_branch <repo> <branch> <path> <content> <message> [NAME=value ...]: someone's commit on a
# pull request's branch.
commit_to_branch() {
  local repo="$1" branch="$2" path="$3" content="$4" message="$5" seed="$TMP/seed/$1"
  shift 5
  git -C "$seed" fetch --quiet origin "$branch"
  git -C "$seed" checkout --quiet --detach FETCH_HEAD
  printf '%s\n' "$content" >"$seed/$path"
  git -C "$seed" add -A
  env "$@" git -C "$seed" commit --quiet -m "$message"
  git -C "$seed" push --quiet origin "HEAD:refs/heads/$branch"
  git -C "$seed" checkout --quiet main
}

# Someone else's commits on the bump branch are not pushed over: a new push would drop what they added
# from the pull request.
branch=bump/companion-capture-0.2.1
remotes 0.2.0 0.2.0
publish 0.2.1
edited="$(remote homebrew-tap show "$branch:$CASK" | awk '/^end$/ { print "  depends_on :macos" } 1')"
commit_to_branch homebrew-tap $branch "$CASK" "$edited" "Require macOS in the cask"
commit_to_branch homebrew-tap $branch NOTES.md "tried on a clean Mac" "Add review notes"
before="$(tips)"
publish 0.2.1
[[ $STATUS != 0 && "$(tips)" == "$before" ]] || fail "a re-run pushed over a reviewer's commits"
says "Require macOS in the cask" || fail "the refusal does not name the reviewer's edit"
says "Add review notes" || fail "the refusal does not name the reviewer's other commit"
says "Set allow_overwrite" || fail "the refusal does not say how to go ahead"

# A dry run reports the refusal without failing.
run 0.2.1
[[ $STATUS == 0 && "$(tips)" == "$before" ]] || fail "a dry run over a reviewer's commits failed or wrote"
says "would be refused without allow_overwrite" || fail "a dry run does not say publishing would be refused"
if says "would open or update"; then fail "a refused dry run still says publishing would open pull requests"; fi

# allow_downgrade is a different question, and a rebuilt release writes neither repository.
BUILD=2 publish 0.2.1 ALLOW_DOWNGRADE=true
[[ $STATUS != 0 && "$(tips)" == "$before" ]] || fail "a refusal for the tap still wrote to a repository"

# allow_overwrite pushes on top, keeping the commits in the history and naming what it replaced.
old="$(tip homebrew-tap $branch)"
BUILD=2 publish 0.2.1 ALLOW_OVERWRITE=true
[[ $STATUS == 0 && "$(pulls)" == 2 ]] || fail "allow_overwrite did not go ahead"
remote homebrew-tap merge-base --is-ancestor "$old" "$branch" || fail "allow_overwrite rewrote the branch"
[[ "$(proposes homebrew-tap $branch)" == "$CASK" ]] || fail "after allow_overwrite the pull request changes more than the cask"
says "Require macOS in the cask" || fail "the run does not name what it replaced"
grep -qF "Add review notes" <<<"$(remote homebrew-tap log -1 --format=%B "$branch")" ||
  fail "the new commit does not name what it replaced"
if grep -qF "Add review notes" <<<"$(remote scoop-bucket log -1 --format=%B "$branch")"; then
  fail "the bucket's commit names the tap's commits"
fi

# What was replaced does not hold the next push.
BUILD=3 publish 0.2.1
[[ $STATUS == 0 ]] || fail "a replaced commit still holds the branch"
grep -qF "build 3" <<<"$(remote homebrew-tap show "$branch:$CASK")" || fail "the branch does not hold the newest cask"

# A commit beside the cask is left alone while nothing needs pushing, and refused once something does.
remotes 0.2.0 0.2.0
publish 0.2.1
commit_to_branch homebrew-tap $branch NOTES.md "tried on a clean Mac" "Add review notes"
before="$(tips)"
publish 0.2.1
[[ $STATUS == 0 && "$(tips)" == "$before" ]] || fail "a run with nothing to push refused or wrote"
commit_to_main homebrew-tap "$CASK" "$(printf 'cask "companion-capture" do\n  version "0.2.0"\n  # build 9\nend')"
old="$(tip homebrew-tap $branch)"
publish 0.2.1
[[ $STATUS != 0 && "$(tip homebrew-tap $branch)" == "$old" ]] || fail "a changed default branch pushed over a reviewer's commit"

# With the stale branch's pull request gone, allow_overwrite opens a new one that says what it replaced.
rm "$GH_STUB_DIR"/homebrew-tap.*
publish 0.2.1 ALLOW_OVERWRITE=true
[[ $STATUS == 0 && "$(pulls)" == 2 ]] || fail "allow_overwrite did not open a new pull request"
grep -qF "Add review notes" "$GH_STUB_DIR"/homebrew-tap.* || fail "the new pull request does not name what was replaced"

# The script's own commits alone are its to replace: the bot as author and committer, under its title.
bot='github-actions[bot]'
mail='41898282+github-actions[bot]@users.noreply.github.com'
author=(GIT_AUTHOR_NAME="$bot" GIT_AUTHOR_EMAIL="$mail")
committer=(GIT_COMMITTER_NAME="$bot" GIT_COMMITTER_EMAIL="$mail")
remotes 0.2.0 0.2.0
publish 0.2.1
commit_to_branch homebrew-tap $branch NOTES.md autofix "style: autofix" "${author[@]}" "${committer[@]}"
BUILD=2 publish 0.2.1
[[ $STATUS != 0 ]] || fail "another workflow's commit was pushed over"
remotes 0.2.0 0.2.0
publish 0.2.1
commit_to_branch homebrew-tap $branch NOTES.md amended "companion-capture 0.2.1" "${author[@]}"
BUILD=2 publish 0.2.1
[[ $STATUS != 0 ]] || fail "a commit someone else made under the script's title was pushed over"

echo "ok  publish-package-managers.sh"
