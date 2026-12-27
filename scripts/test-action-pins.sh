#!/usr/bin/env bash
#
# Test scripts/check-action-pins.sh against local repositories.

set -euo pipefail

check="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check-action-pins.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null

git init --quiet --initial-branch=main "${tmp}/up/owner/action"
up() { git -C "${tmp}/up/owner/action" -c user.name=t -c user.email=t@example.com "$@"; }
up config uploadpack.allowFilter true
up commit --quiet --allow-empty -m one
one="$(up rev-parse HEAD)"
up tag -a v1.0.0 -m v1.0.0
up commit --quiet --allow-empty -m two
two="$(up rev-parse HEAD)"
up tag v2.0.0
# As in a fork: the commit can be fetched by its ID, but no branch or tag has it.
fork="$(up commit-tree -p "${two}" -m fork "HEAD^{tree}")"

# Check a workflow that has a good pin and then the step $1.
run() {
  mkdir -p "${tmp}/scan"
  printf 'steps:\n  - uses: owner/action@%s # v1.0.0 (sha-pinned)\n%b\n' "${one}" "$1" >"${tmp}/scan/ci.yml"
  ACTION_PINS_BASE_URL="file://${tmp}/up" "${check}" "${tmp}/scan" 2>&1
}
accepts() { run "  - uses: $1" >/dev/null || { echo "not ok - rejected: $1" >&2; exit 1; }; echo "ok - accepts $2"; }
# $2 is in the error, so that a check failing for another reason is noticed.
rejects_step() {
  local out
  if out="$(run "$1")"; then echo "not ok - accepted: $1" >&2; exit 1; fi
  [[ ${out} == *"$2"* ]] || { echo "not ok - wrong error for $1: ${out}" >&2; exit 1; }
  echo "ok - rejects $3"
}
rejects() { rejects_step "  - uses: $1" "$2" "$3"; }

accepts "owner/action@${one} # v1.0.0 (sha-pinned)" 'an annotated tag'
accepts "owner/action@${two} # v2.0.0 (sha-pinned)" 'a lightweight tag'
accepts "owner/action/sub/dir@${two} # v2.0.0" 'an action in a subdirectory'
accepts "owner/action@${one} # main (sha-pinned)" 'an older commit of a branch'
rejects "owner/action@v1.0.0" 'not a pinned action' 'a movable tag'
rejects "owner/action@${one}" 'no tag or branch' 'a pin without a comment'
rejects "owner/action@${one} # v2.0.0 (sha-pinned)" 'does not hold' 'the commit of another tag'
rejects "owner/action@${fork} # v2.0.0 (sha-pinned)" 'does not hold' 'a fork commit named as a tag'
rejects "owner/action@${fork} # main (sha-pinned)" 'does not hold' 'a fork commit named as a branch'
rejects "owner/action@${one} # v9.9.9 (sha-pinned)" 'does not hold' 'a tag that does not exist'
rejects "owner/absent@${one} # v1.0.0 (sha-pinned)" 'could not read' 'a repository that cannot be read'
accepts './.github/actions/local' 'an action of this repository'
for step in '  - uses:  evil/x@v1' '  - uses:\tevil/x@v1' '  -  uses: evil/x@v1' '  - "uses": evil/x@v1' \
  '  - uses : evil/x@v1' '  - {uses: evil/x@v1}' '  - uses: >-\n      evil/x@v1' '  - uses: &a evil/x@v1' \
  '  - uses: ./elsewhere/action' \
  "  - {uses: owner/action@${one}, name: x}" "  - uses: owner/action@${one} }, {uses: evil/x@v1}" \
  '  - uses: ./.github/a }, {uses: evil/x@v1}' '  - "\\x75ses": evil/x@v1' '  - ? uses\n    : evil/x@v1' '  - uses: docker://alpine:latest'; do
  rejects_step "${step}" 'not a pinned action' "${step}"
done
for break in '\r' '\x00' '\xc2\x85' '\xe2\x80\xa8'; do
  rejects_step "  # a comment${break}  - uses: evil/x@v1" 'a carriage return, NUL' "a line break as ${break}"
done
