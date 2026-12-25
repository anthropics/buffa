#!/usr/bin/env bash
#
# Every third-party GitHub Action in .github must be pinned to a full commit
# SHA. A movable tag (@v4, @stable, @master) is resolved again on each run, so a
# retag upstream executes code this repository never reviewed.
#
# GitHub also resolves owner/repo@SHA for a commit that exists only in a fork of
# owner/repo. So the trailing comment must name the tag or branch of owner/repo
# that the SHA comes from: a tag must point at the SHA, and a branch must
# contain it. This needs the network.
#
# Usage: check-action-pins.sh [directory to scan]

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
scan_dir="${1:-${repo_root}/.github}"
# Where the actions' repositories are. The test overrides it.
base_url="${ACTION_PINS_BASE_URL:-https://github.com}"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT
fail=0

# Run a command that needs the network, up to three times.
retry() {
  "$@" || { sleep 2; "$@"; } || { sleep 5; "$@"; }
}

# Succeeds if tag or branch $2 of repository $1 holds commit $3. Returns 2 if
# the repository could not be read.
pin_matches() {
  local url="${base_url}/$1" refs
  refs="$(retry git ls-remote "${url}" "refs/tags/$2" "refs/tags/$2^{}" "refs/heads/$2")" || return 2
  if [[ ${refs} == *refs/tags/* ]]; then
    [[ $'\n'${refs} =~ $'\n'$3[[:space:]]+refs/tags/ ]]
    return
  fi
  [[ -n ${refs} ]] || return 1
  git init --quiet "${tmp}/branch"
  retry git -C "${tmp}/branch" fetch --quiet --filter=tree:0 "${url}" "refs/heads/$2" || return 2
  # Not grep -q: it stops reading at the match, and pipefail then reports
  # git's broken pipe.
  git -C "${tmp}/branch" rev-list FETCH_HEAD | grep -x "$3" >/dev/null
}

# Every line that could hold a `uses` key, however YAML lets it be spelled. A
# line that the pattern below doesn't match then fails, rather than being
# skipped. A lone carriage return also ends a line in YAML.
pins="$(
  find "${scan_dir}" -type f \( -name '*.yml' -o -name '*.yaml' \) -print0 |
    xargs -0 awk 1 | tr '\r' '\n' |
    { grep -E "(^|[^A-Za-z0-9_-])uses[\"']?[[:space:]]*:" || true; } |
    { grep -vE '^[[:space:]]*(#|(- )?uses: \./\.github/)' || true; } |
    sed -E 's/^[[:space:]]*(- )?//' | sort -u
)"

while IFS= read -r line; do
  [[ -n ${line} ]] || continue
  if [[ ! ${line} =~ ^uses:\ ([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)(/[^@\ ]*)?@([0-9a-f]{40})([[:space:]]|$) ]]; then
    echo "error: not a pinned action, or not written as \"uses: owner/repo@SHA # tag\": ${line}" >&2
    fail=1
    continue
  fi
  action="${BASH_REMATCH[1]}" sha="${BASH_REMATCH[3]}"
  if [[ ! ${line} =~ \#\ ([A-Za-z0-9_./-]+) ]]; then
    echo "error: no tag or branch in a trailing comment: ${line}" >&2
    fail=1
    continue
  fi
  ref="${BASH_REMATCH[1]}" status=0
  pin_matches "${action}" "${ref}" "${sha}" || status=$?
  if [[ ${status} -eq 2 ]]; then
    echo "error: could not read ${base_url}/${action}: ${line}" >&2
    fail=1
  elif [[ ${status} -ne 0 ]]; then
    echo "error: ${ref} of ${action} does not hold this commit: ${line}" >&2
    fail=1
  fi
done <<<"${pins}"

if [[ ${fail} -ne 0 ]]; then
  echo "Pin each action to a 40-character commit SHA, with its tag or branch in a trailing comment." >&2
  exit 1
fi
