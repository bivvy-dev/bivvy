#!/bin/sh
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

expect_logged() {
  if grep -qx -- "$2" "$work_root/stub.log"; then
    passed=$((passed + 1))
  else
    record_failure "$1 (cargo was called with: $(cat "$work_root/stub.log"))"
  fi
}

expect_not_logged() {
  if grep -qx -- "$2" "$work_root/stub.log"; then
    record_failure "$1 (cargo was called with: $(cat "$work_root/stub.log"))"
  else
    passed=$((passed + 1))
  fi
}

expect_nothing_logged() {
  if [ -s "$work_root/stub.log" ]; then
    record_failure "$1 (cargo was called with: $(cat "$work_root/stub.log"))"
  else
    passed=$((passed + 1))
  fi
}

test_format() {
  new_repo format
  : > "$work_root/stub.log"
  expect_status "format runs" pass format
  expect_logged "format formats the whole workspace" "fmt --all"
  STUB_CARGO_STATUS=1 expect_status "a failing format fails" fail format
}

test_targeted_tests() {
  new_repo targeted
  : > "$work_root/stub.log"
  expect_status "targeted tests without a filter fail" fail targeted-tests
  expect_output "the missing filter is named" "name the tests to run"
  expect_nothing_logged "no tests run without a filter"
  TEST_FILTER=--workspace expect_status "a cargo option as the filter fails" fail targeted-tests
  expect_nothing_logged "no tests run with an option as the filter"
  TEST_FILTER=runner::run_lock expect_status "a filter runs only the matching tests" pass targeted-tests
  expect_logged "the filter is passed to cargo" "test --all-features --locked runner::run_lock"
  expect_logged "the matching tests are listed first" "test --all-features --locked runner::run_lock -- --list --format terse"
  expect_logged "the tests run through the nubs test queue" "nubs queue run test -- cargo test --all-features --locked runner::run_lock"
  : > "$work_root/stub.log"
  TEST_FILTER=run_lock TEST_TARGET=lib expect_status "the library target runs" pass targeted-tests
  expect_logged "the library target is passed to cargo" "test --all-features --locked --lib run_lock"
  : > "$work_root/stub.log"
  TEST_FILTER=parses TEST_TARGET=doc expect_status "the doc tests target runs" pass targeted-tests
  expect_logged "the doc tests target is passed to cargo" "test --all-features --locked --doc parses"
  : > "$work_root/stub.log"
  TEST_FILTER=cancel TEST_TARGET=integration expect_status "an integration test target runs" pass targeted-tests
  expect_logged "the integration test target is passed to cargo" "test --all-features --locked --test integration cancel"
  : > "$work_root/stub.log"
  TEST_FILTER=cancel TEST_TARGET=--release expect_status "a cargo option as the target fails" fail targeted-tests
  expect_nothing_logged "no tests run with an option as the target"
  TEST_FILTER=cancel STUB_CARGO_STATUS=1 expect_status "failing tests fail" fail targeted-tests
}

test_targeted_test_limits() {
  new_repo limits
  : > "$work_root/stub.log"
  TEST_FILTER=nothing STUB_TEST_COUNT=0 expect_status "a filter that matches no tests fails" fail targeted-tests
  expect_output "the empty match is named" "no tests match nothing"
  expect_not_logged "no tests run when none match" "test --all-features --locked nothing"
  : > "$work_root/stub.log"
  TEST_FILTER=:: TEST_TARGET=integration STUB_TEST_COUNT=51 expect_status "a filter that matches more than 50 tests fails" fail targeted-tests
  expect_output "the count and limit are named" "51 tests match ::, more than 50"
  expect_not_logged "no tests run when too many match" "test --all-features --locked --test integration ::"
  : > "$work_root/stub.log"
  TEST_FILTER=run_lock STUB_TEST_COUNT=50 expect_status "a filter that matches exactly 50 tests runs" pass targeted-tests
  expect_logged "the tests at the limit run" "test --all-features --locked run_lock"
  TEST_FILTER=run_lock STUB_LIST_STATUS=101 expect_status "a test build that fails while listing fails" fail targeted-tests
  expect_output "the listing failure is named" "could not list the tests that match run_lock"
}

test_format
test_targeted_tests
test_targeted_test_limits
finish
