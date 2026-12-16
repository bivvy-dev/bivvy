#!/bin/sh
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

test_review_and_commit() {
  new_repo review
  COMMIT_MESSAGE="$(printf 'Add two\n\nAdds the two function.')"
  export COMMIT_MESSAGE
  stage_line src/lib.rs 'pub fn two() -> u32 { 2 }'
  STUB_REVIEW=findings expect_status "review findings fail" fail review
  expect_output "the findings are shown" "a.rs:1: bad"
  STUB_REVIEW=clean-with-findings expect_status "a clean verdict with findings fails" fail review
  STUB_REVIEW=garbage expect_status "an unreadable verdict fails" fail review
  expect_status "the review is not recorded after failures" fail passed review
  expect_status "the commit refuses without a clean review" fail commit
  STUB_REVIEW=clean expect_status "a clean review passes" pass review
  if grep -q "## The staged change" "$work_root/review-prompt" && grep -q "pub fn two" "$work_root/review-prompt.diff"; then
    passed=$((passed + 1))
  else
    record_failure "the reviewer gets the staged change in its prompt"
  fi
  if grep -q -- "--tools Read,Grep,Glob --allowedTools Read,Grep,Glob --strict-mcp-config --restricted" "$work_root/review-args"; then
    passed=$((passed + 1))
  else
    record_failure "the reviewer can only read files (args: $(cat "$work_root/review-args"))"
  fi
  expect_status "the clean review is recorded" pass passed review
  expect_status "the commit refuses while a step has not passed" fail commit
  expect_status "format runs" pass run format-check -- cargo fmt --all -- --check
  expect_status "the crate tests run" pass run test-suite -- cargo test
  expect_status "the commit succeeds once everything passed" pass commit
  if [ "$(git log -1 --format=%s)" = "Add two" ]; then
    passed=$((passed + 1))
  else
    record_failure "the commit has the checked subject"
  fi
  COMMIT_MESSAGE="$(printf 'Add two again\n\nAdds the two function.')" expect_status "a new message needs a new review" fail passed review
  unset COMMIT_MESSAGE
}

test_reviewer_choices() {
  new_repo reviewers
  COMMIT_MESSAGE="$(printf 'Add two\n\nAdds the two function.')"
  export COMMIT_MESSAGE
  stage_line src/lib.rs 'pub fn two() -> u32 { 2 }'
  GATE_REVIEWER=nobody expect_status "an unknown reviewer fails" fail review
  expect_output "the reviewer choices are named" "GATE_REVIEWER must be claude or codex"
  GATE_REVIEWER=codex STUB_REVIEW=findings expect_status "codex findings fail" fail review
  expect_output "codex findings are shown" "a.rs:1: bad"
  GATE_REVIEWER=codex STUB_REVIEW=clean expect_status "a clean codex review passes" pass review
  unset COMMIT_MESSAGE
}

test_review_tab() {
  new_repo tab
  COMMIT_MESSAGE="$(printf 'Add three\n\nAdds the three function.')"
  export COMMIT_MESSAGE
  stage_line src/lib.rs 'pub fn three() -> u32 { 3 }'
  : > "$work_root/stub.log"
  GATE_TEST_REX_BLOCK=stub-pane STUB_REVIEW=findings expect_status "findings in a review tab fail" fail review
  if grep -q "rex window new -s stub-pane bivvy review" "$work_root/stub.log" && grep -q "rex block close stub-block" "$work_root/stub.log" && ! grep -q -- "--keep-open" "$work_root/stub.log"; then
    passed=$((passed + 1))
  else
    record_failure "the review opens in a tab that closes itself, and is closed after findings"
  fi
  : > "$work_root/stub.log"
  GATE_TEST_REX_BLOCK=stub-pane STUB_REVIEW=clean expect_status "a clean review in a tab passes" pass review
  if grep -q "rex block close stub-block" "$work_root/stub.log"; then
    passed=$((passed + 1))
  else
    record_failure "the review tab closes after a clean review"
  fi
  COMMIT_MESSAGE="$(printf 'Add three again\n\nAdds the three function.')"
  GATE_TEST_REX_BLOCK=stub-pane STUB_REX_CLOSED=1 expect_status "a review tab closed before it finishes fails" fail review
  COMMIT_MESSAGE="$(printf 'Add three once more\n\nAdds the three function.')"
  GATE_TEST_REX_BLOCK=stub-pane STUB_REX_FAIL=1 STUB_REVIEW=clean expect_status "the review runs in place when no tab can open" pass review
  unset COMMIT_MESSAGE
}

test_review_and_commit
test_reviewer_choices
test_review_tab
finish