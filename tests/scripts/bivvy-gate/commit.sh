#!/bin/sh
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

test_amend_commit() {
  new_repo amend
  git checkout -q -b feature
  printf 'pub fn b() -> u32 { 2 }\n' >> src/lib.rs
  git add src/lib.rs
  GIT_AUTHOR_NAME="Other Person" GIT_AUTHOR_EMAIL=other@example.com GIT_AUTHOR_DATE="1764583200 +0000" git commit -q -m "Add b"
  old_parent="$(git rev-parse HEAD~1)"
  old_author="$(git log -1 --format='%an %ae %ad' --date=raw)"
  stage_line src/lib.rs 'pub fn c() -> u32 { 3 }'
  staged="$(git write-tree)"
  COMMIT_MESSAGE="$(printf 'Add b and c\n\nAdds the b and c functions.')"
  export COMMIT_MESSAGE
  pass_every_step "the amend"
  expect_status "the commit folds the change into the branch commit" pass commit
  expect_equal "the branch still has one commit ahead of main" "$(git rev-list --count main..HEAD)" 1
  expect_equal "the amended commit keeps the old parent" "$(git rev-parse HEAD~1)" "$old_parent"
  expect_equal "the amended commit has the staged tree" "$(git rev-parse 'HEAD^{tree}')" "$staged"
  expect_equal "the amended commit keeps the original author" "$(git log -1 --format='%an %ae %ad' --date=raw)" "$old_author"
  expect_equal "the amended commit has the checked subject" "$(git log -1 --format=%s)" "Add b and c"
  unset COMMIT_MESSAGE
}

test_head_moved() {
  new_repo moved
  stage_line src/lib.rs 'pub fn two() -> u32 { 2 }'
  COMMIT_MESSAGE="$(printf 'Add two\n\nAdds the two function.')"
  export COMMIT_MESSAGE
  pass_every_step "the moved head"
  git stash -q
  printf 'notes\n' > notes.txt
  git add notes.txt
  git commit -q -m "Add notes"
  moved="$(git rev-parse HEAD)"
  git stash pop -q
  git add src/lib.rs
  expect_status "the commit refuses after HEAD moved" fail commit
  expect_equal "HEAD is left where it moved to" "$(git rev-parse HEAD)" "$moved"
  unset COMMIT_MESSAGE
}

test_amend_commit
test_head_moved
finish