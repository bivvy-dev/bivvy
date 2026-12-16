#!/bin/sh
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

test_commit_mode() {
  new_repo mode
  COMMIT_MESSAGE="$(printf 'Add a value\n\nAdds a value.')"
  export COMMIT_MESSAGE
  expect_status "the message step runs on main" pass message
  expect_output "main gets a new commit" "new commit"
  git checkout -q -b feature
  printf 'pub fn b() -> u32 { 2 }\n' >> src/lib.rs
  git commit -qam "Add b"
  expect_status "the message step runs on a branch" pass message
  expect_output "a branch ahead of main folds into its last commit" "folded into the last commit"
  git checkout -q main
  git merge -q --ff-only feature
  git checkout -q feature
  expect_status "the message step runs after a merge" pass message
  expect_output "a branch whose commit is on main gets a new commit" "new commit"
  unset COMMIT_MESSAGE
}

rewrite_main_after_branching() {
  git checkout -q -b feature
  git checkout -q main
  printf 'pub fn rewritten() -> u32 { 9 }\n' >> src/lib.rs
  git commit -q -a --amend -m "Start the fixture, rewritten"
  git checkout -q feature
}

test_rewritten_main() {
  new_repo rewritten
  rewrite_main_after_branching
  old_head="$(git rev-parse HEAD)"
  printf 'notes\n' > notes.txt
  git add notes.txt
  COMMIT_MESSAGE="$(printf 'Add notes\n\nAdds the notes file.')"
  export COMMIT_MESSAGE
  expect_status "the message step moves a branch off a rewritten main commit" pass message
  expect_output "the move is reported" "Moved this branch onto main"
  expect_output "the change becomes a new commit" "new commit"
  expect_equal "the branch now sits on main" "$(git rev-parse HEAD)" "$(git rev-parse main)"
  expect_equal "the staged change is still staged" "$(git diff --cached --name-only)" "notes.txt"
  if [ "$old_head" != "$(git rev-parse HEAD)" ]; then passed=$((passed + 1)); else record_failure "the branch moved"; fi
  unset COMMIT_MESSAGE
}

test_rewritten_main_conflict() {
  new_repo rewritten-conflict
  rewrite_main_after_branching
  old_head="$(git rev-parse HEAD)"
  printf 'pub fn rewritten() -> u32 { 1 }\n' >> src/lib.rs
  git add src/lib.rs
  staged_before="$(git diff --cached)"
  COMMIT_MESSAGE="$(printf 'Add a value\n\nAdds a value.')"
  export COMMIT_MESSAGE
  expect_status "a conflicting change stops the message step" fail message
  expect_output "the fix is named" "git rebase --autostash --onto main"
  expect_equal "the branch is left where it was" "$(git rev-parse HEAD)" "$old_head"
  expect_equal "the staged change is restored" "$(git diff --cached)" "$staged_before"
  unset COMMIT_MESSAGE
}

test_branch_with_own_commit_still_amends() {
  new_repo own-commit
  git checkout -q -b feature
  printf 'pub fn b() -> u32 { 2 }\n' >> src/lib.rs
  git commit -q -a -m "Add b"
  stage_line src/lib.rs 'pub fn c() -> u32 { 3 }'
  COMMIT_MESSAGE="$(printf 'Add b and c\n\nAdds b and c.')" expect_status "a branch with its own commit is not moved" pass message
  expect_output "it still folds into its own commit" "folded into the last commit"
}

test_commit_mode
test_rewritten_main
test_rewritten_main_conflict
test_branch_with_own_commit_still_amends
finish
