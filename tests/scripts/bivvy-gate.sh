#!/bin/sh
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/bivvy-gate/support/fixtures.sh"

test_dispatch() {
  new_repo dispatch
  expect_status "an unknown command fails" fail no-such-command
  expect_output "the usage is shown" "usage: bivvy-gate.sh"
  expect_status "run without a step fails" fail run
  expect_status "passed without a step fails" fail passed
  COMMIT_MESSAGE="$(printf 'Add a value\n\nAdds a value.')" expect_status "a known command runs" pass message
}

test_dispatch
finish