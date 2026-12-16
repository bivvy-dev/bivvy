#!/bin/sh
# shellcheck disable=SC2016
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

test_message() {
  new_repo message
  COMMIT_MESSAGE="$(printf 'Add a value\n\nAdds the value function.')" expect_status "a complete message passes" pass message
  expect_output "the message step says main gets a new commit" "new commit"
  COMMIT_MESSAGE="Add a value" expect_status "a message without a body fails" fail message
  COMMIT_MESSAGE="$(printf 'Add a value.\n\nBody.')" expect_status "a subject ending in a period fails" fail message
  COMMIT_MESSAGE="$(printf 'Add a value that is described by a subject line that is much longer than the allowed limit\n\nBody.')" expect_status "a long subject fails" fail message
  COMMIT_MESSAGE="$(printf 'Add a subject line that is exactly fifty chars okx\n\nBody.')" expect_status "a 50-character subject passes" pass message
  COMMIT_MESSAGE="$(printf 'Add a subject line that is exactly fifty-one charsx\n\nBody.')" expect_status "a 51-character subject fails" fail message
  COMMIT_MESSAGE="$(printf 'Add a value\nBody without a blank line.')" expect_status "a missing blank line fails" fail message
  COMMIT_MESSAGE="$(printf 'Add a value\n\nBody \342\200\224 with a dash.')" expect_status "an em-dash fails" fail message
}

test_commit_msg_hook() {
  new_repo hook
  COMMIT_MESSAGE="$(printf 'Add a value\n\nAdds the value function.')"
  export COMMIT_MESSAGE
  printf '#!/bin/sh\nexit 1\n' > hooks/commit-msg
  expect_status "a message the commit-msg hook rejects fails" fail message
  expect_output "the hook rejection is named" "the commit-msg hook rejected the message"
  git config core.hooksPath "$repo/missing-hooks"
  expect_status "a missing commit-msg hook fails" fail message
  expect_output "the missing hook is named" "no commit-msg hook can run"
  mkdir -p "$work_root/wrapper-hooks"
  printf '%s\n' '#!/bin/sh' 'exec "$(GIT_CONFIG_PARAMETERS= git rev-parse --git-path hooks)/commit-msg" "$@"' > "$work_root/wrapper-hooks/commit-msg"
  chmod +x "$work_root/wrapper-hooks/commit-msg"
  GIT_CONFIG_PARAMETERS="'core.hooksPath=$work_root/wrapper-hooks'" expect_status "a hook path set only for this process does not hide the repo's missing hook" fail message
  expect_output "the repo's missing hook is named" "no commit-msg hook can run at .*/missing-hooks/commit-msg"
  git config core.hooksPath "$repo/hooks"
  printf '#!/bin/sh\nexit 1\n' > hooks/commit-msg
  GIT_CONFIG_PARAMETERS="'core.hooksPath=$work_root/wrapper-hooks'" expect_status "a wrapper hook that hands off to the repo's hook still rejects" fail message
  expect_output "the repo's hook rejection is named" "the commit-msg hook rejected the message"
  mkdir -p "$work_root/empty-hooks"
  GIT_CONFIG_PARAMETERS="'core.hooksPath=$work_root/empty-hooks'" expect_status "a hook path set only for this process with no commit-msg hook fails" fail message
  expect_output "the skipped hook is reported as a rejection" "the commit-msg hook rejected the message"
  unset COMMIT_MESSAGE
}

test_message
test_commit_msg_hook
finish