#!/bin/sh
set -eu

gate_modules="$(cd "$(dirname "$0")" && pwd)/bivvy-gate"
# shellcheck source=scripts/bivvy-gate/common.sh
. "$gate_modules/common.sh"
# shellcheck source=scripts/bivvy-gate/branch.sh
. "$gate_modules/branch.sh"
# shellcheck source=scripts/bivvy-gate/message.sh
. "$gate_modules/message.sh"
# shellcheck source=scripts/bivvy-gate/records.sh
. "$gate_modules/records.sh"
# shellcheck source=scripts/bivvy-gate/comments.sh
. "$gate_modules/comments.sh"
# shellcheck source=scripts/bivvy-gate/sensitive.sh
. "$gate_modules/sensitive.sh"
# shellcheck source=scripts/bivvy-gate/review.sh
. "$gate_modules/review.sh"
# shellcheck source=scripts/bivvy-gate/commit.sh
. "$gate_modules/commit.sh"
# shellcheck source=scripts/bivvy-gate/implement.sh
. "$gate_modules/implement.sh"

run_gate_tests() {
  status=0
  for test_file in tests/scripts/bivvy-gate.sh tests/scripts/bivvy-gate/*.sh; do
    printf '%s\n' "$test_file"
    sh "$test_file" || status=1
  done
  return "$status"
}

cd "$(repo_root)"

command_name="${1:-}"
[ $# -gt 0 ] && shift

case "$command_name" in
  run)
    [ $# -gt 0 ] || fail "usage: bivvy-gate.sh run <step> -- <command>" 2
    step="$1"
    shift
    run_recorded "$step" "$@"
    ;;
  passed)
    [ $# -eq 1 ] || fail "usage: bivvy-gate.sh passed <step>" 2
    [ "$1" != "review" ] || require_message
    step_passed "$1" "$(staged_tree)"
    ;;
  message)
    move_onto_rewritten_main
    message_file="$(checked_message_file)"
    rm -f "$message_file"
    describe_commit_mode
    ;;
  review)
    review
    ;;
  comments)
    review_base >/dev/null
    check_comments
    ;;
  sensitive-info)
    require_message
    check_sensitive
    ;;
  commit)
    commit_staged
    ;;
  test-gate)
    run_gate_tests
    ;;
  format)
    format_code
    ;;
  targeted-tests)
    run_targeted_tests
    ;;
  reviewer-pane)
    [ $# -eq 2 ] || fail "usage: bivvy-gate.sh reviewer-pane <claude|codex> <folder>" 2
    reviewer_pane "$1" "$2"
    ;;
  *)
    fail "usage: bivvy-gate.sh run <step> -- <command> | passed <step> | message | comments | sensitive-info | review | commit | test-gate | format | targeted-tests" 2
    ;;
esac