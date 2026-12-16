# shellcheck shell=sh

on_a_main_branch() {
  branch="$(git symbolic-ref --quiet --short HEAD)" || return 1
  [ "$branch" = "main" ]
}

head_is_on_main() {
  for ref in refs/heads/main $(git for-each-ref --format='%(refname)' 'refs/remotes/*/main'); do
    if git merge-base --is-ancestor HEAD "$ref" 2>/dev/null; then
      return 0
    fi
  done
  return 1
}

was_main_tip() {
  git rev-list --walk-reflogs refs/heads/main 2>/dev/null | grep -qx "$(git rev-parse HEAD)"
}

branch_sits_on_rewritten_main() {
  git rev-parse --verify --quiet refs/heads/main >/dev/null || return 1
  ! on_a_main_branch && ! head_is_on_main && was_main_tip
}

restore_branch() {
  git reset --quiet --hard "$1"
  git stash pop --quiet --index || fail "could not restore your changes; they are kept in git stash" 2
}

move_onto_rewritten_main() {
  branch_sits_on_rewritten_main || return 0
  old_head="$(git rev-parse HEAD)"
  new_base="$(git rev-parse refs/heads/main)"
  patches="$(mktemp -d)"
  git diff --cached --binary > "$patches/staged.diff"
  git diff --binary > "$patches/unstaged.diff"
  stashed=false
  if [ -s "$patches/staged.diff" ] || [ -s "$patches/unstaged.diff" ]; then
    git stash push --quiet --message "bivvy-gate: moving onto main" || fail "could not set your changes aside" 2
    stashed=true
  fi
  git reset --quiet --keep "$new_base" || fail "could not move this branch onto main" 2
  if [ -s "$patches/staged.diff" ] && ! git apply --index --3way "$patches/staged.diff" >/dev/null 2>&1; then
    rm -rf "$patches"
    restore_branch "$old_head"
    fail "this branch sits on $(git rev-parse --short "$old_head"), which main replaced with $(git rev-parse --short "$new_base"), and your staged changes conflict with main. Run: git rebase --autostash --onto main $(git rev-parse --short "$old_head"), resolve the conflicts keeping both sides, stage your changes, and run the commit workflow again"
  fi
  if [ -s "$patches/unstaged.diff" ] && ! git apply --3way "$patches/unstaged.diff" >/dev/null 2>&1; then
    rm -rf "$patches"
    restore_branch "$old_head"
    fail "this branch sits on $(git rev-parse --short "$old_head"), which main replaced, and your unstaged edits conflict with main; stage or discard them, then run the commit workflow again"
  fi
  rm -rf "$patches"
  if [ "$stashed" = true ]; then
    git stash drop --quiet
  fi
  printf 'Moved this branch onto main: it sat on %s, which main replaced with %s. Your changes were reapplied.\n' "$(git rev-parse --short "$old_head")" "$(git rev-parse --short "$new_base")"
}

amending() {
  git rev-parse --verify --quiet 'HEAD~1' >/dev/null || return 1
  ! on_a_main_branch && ! head_is_on_main
}

review_base() {
  if amending; then
    git rev-parse --verify --quiet 'HEAD~1' || fail "there is no earlier commit to amend onto"
  else
    git rev-parse --verify --quiet HEAD || fail "the repository has no commits yet" 2
  fi
}

describe_commit_mode() {
  if amending; then
    printf 'This change will be folded into the last commit on this branch, "%s", because that commit is not on main yet. Give the message the combined commit should have.\n' "$(git log -1 --format=%s)"
  else
    printf 'This change will be a new commit on top of "%s".\n' "$(git log -1 --format=%s)"
  fi
}