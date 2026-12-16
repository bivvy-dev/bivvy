#!/bin/sh
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

test_recorded_steps() {
  new_repo records
  stage_line src/lib.rs 'pub fn two() -> u32 { 2 }'
  expect_status "a step whose files are clean runs and is recorded" pass run format-check -- cargo fmt --all -- --check
  expect_status "the recorded step counts as passed" pass passed format-check
  expect_status "a dependent step runs once its requirement passed" pass run test-suite -- cargo test
  stage_line src/lib.rs 'pub fn three() -> u32 { 3 }'
  expect_status "a change to the step's files makes the pass stale" fail passed format-check
  expect_status "a dependent step refuses while its requirement is stale" fail run test-suite -- cargo test
  printf 'pub fn four() -> u32 { 4 }\n' >> src/lib.rs
  expect_status "unstaged edits in the step's files are refused" fail run format-check -- cargo fmt --all -- --check
  git add src/lib.rs
  printf 'loose\n' > src/loose.txt
  expect_status "untracked files in the step's files are refused" fail run format-check -- cargo fmt --all -- --check
  rm src/loose.txt
  STUB_EDIT_FILE="$PWD/src/lib.rs" expect_status "an edit during the step is not recorded" fail run format-check -- cargo fmt --all -- --check
  git checkout -q -- src/lib.rs
  STUB_CARGO_STATUS=1 expect_status "a failing command is not recorded" fail run format-check -- cargo fmt --all -- --check
  expect_status "the failed step is still not passed" fail passed format-check
}

test_build_resources() {
  new_repo resources
  stage_line src/lib.rs 'pub fn two() -> u32 { 2 }'
  gate run format-check -- cargo fmt --all -- --check || record_failure "format for the resource tests"
  GATE_TEST_RUSTC_WRAPPER="" expect_status "a build step refuses when sccache is not the wrapper" fail run test-suite -- cargo test
  expect_output "the missing wrapper is named" "sccache is not set as the rustc wrapper"
  STUB_SCCACHE_STATUS=1 expect_status "a build step refuses when sccache is not working" fail run test-suite -- cargo test
  BIVVY_GATE_MINIMUM_FREE_KIB=999999999999 expect_status "a build step refuses when disk is low" fail run test-suite -- cargo test
  expect_output "the low disk is named" "less than 40 GiB of disk is free"
  mkdir -p target
  printf 'output\n' > target/artifact
  : > "$work_root/stub.log"
  BIVVY_GATE_BUILD_OUTPUT_CAP_KIB=0 expect_status "a build step runs after cleaning oversized build output" pass run test-suite -- cargo test
  if grep -qx "clean" "$work_root/stub.log"; then
    passed=$((passed + 1))
  else
    record_failure "oversized build output is cleaned first"
  fi
}

test_recorded_steps
test_build_resources
finish