# shellcheck shell=sh

commit_staged() {
  message_file="$(checked_message_file)"
  trap 'rm -f "$message_file"' EXIT
  head="$(git rev-parse HEAD)"
  if amending; then
    expected_base="$(git rev-parse --verify --quiet 'HEAD~1')" || fail "there is no earlier commit to amend onto"
  else
    expected_base="$head"
  fi
  tree="$(staged_tree)"
  steps="$(all_steps)"
  [ -n "$steps" ] || fail "no gate steps are staged" 2
  # shellcheck disable=SC2086
  require_steps_passed "$tree" review $steps
  [ "$(review_base)" = "$expected_base" ] || fail "HEAD moved while the gate ran; nothing was committed"
  check_comments
  check_sensitive
  if amending; then
    parents="$(git rev-parse 'HEAD^@')"
  else
    parents="$head"
  fi
  set --
  for parent in $parents; do
    set -- "$@" -p "$parent"
  done
  if amending; then
    GIT_AUTHOR_NAME="$(git log -1 --format=%an)"
    GIT_AUTHOR_EMAIL="$(git log -1 --format=%ae)"
    GIT_AUTHOR_DATE="$(git log -1 --format=%ad --date=raw)"
    export GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_AUTHOR_DATE
  fi
  commit="$(git commit-tree "$tree" "$@" -F "$message_file")" || fail "could not create the commit"
  git update-ref -m "bivvy-gate: commit" HEAD "$commit" "$head" || fail "HEAD moved while the gate ran; nothing was committed"
  git log --oneline -1
  cargo clean || printf 'bivvy-gate: committed, but cargo clean failed\n' >&2
}