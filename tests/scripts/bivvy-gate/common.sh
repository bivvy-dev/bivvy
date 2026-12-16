#!/bin/sh
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

test_step_table() {
  new_repo common
  expect_status "an unknown step fails" fail passed no-such-step
  expect_output "the unknown step is named" "unknown gate step: no-such-step"
  git rm -q --cached .bivvy/gate-steps.tsv
  expect_status "a missing step table fails" fail passed format-check
  expect_output "the missing table is named" "gate-steps.tsv is not staged"
}

test_added_lines() {
  new_repo added
  printf '%s\n' '++ b/not-a-header.rs' 'echo "fine"' > scripts/plus.sh
  git add scripts/plus.sh
  COMMIT_MESSAGE=x expect_status "an added line that looks like a diff header is read as content" pass comments
  printf '%s\n' '++ b/not-a-header.rs' 'echo hi # note' > scripts/plus.sh
  git add scripts/plus.sh
  COMMIT_MESSAGE=x expect_status "a comment after a header-like line is still found" fail comments
  expect_output "the comment is credited to the right file" "scripts/plus.sh:2"
}

test_step_table
test_added_lines
finish