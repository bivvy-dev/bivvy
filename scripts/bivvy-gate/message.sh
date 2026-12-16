# shellcheck shell=sh

subject_limit=50

require_message() {
  [ -n "${COMMIT_MESSAGE:-}" ] || fail "start the run with the commit message: COMMIT_MESSAGE='...' bivvy run -w commit"
}

checked_message_file() {
  require_message
  subject="$(printf '%s\n' "$COMMIT_MESSAGE" | sed -n 1p)"
  separator="$(printf '%s\n' "$COMMIT_MESSAGE" | sed -n 2p)"
  body="$(printf '%s\n' "$COMMIT_MESSAGE" | sed -n '3,$p' | grep -v '^[[:space:]]*$' || true)"
  [ -n "$subject" ] || fail "the commit message needs a subject line"
  [ "$(printf '%s' "$subject" | wc -m)" -le "$subject_limit" ] || fail "the subject line is longer than $subject_limit characters"
  case "$subject" in
    *.) fail "the subject line ends with a period" ;;
  esac
  [ -z "$separator" ] || fail "the subject line must be followed by a blank line"
  [ -n "$body" ] || fail "the commit message needs a body listing what the commit accomplishes and contains"
  printf '%s' "$COMMIT_MESSAGE" | perl -CS -ne 'exit 1 if /[\x{2014}\x{1F000}-\x{1FAFF}\x{2600}-\x{27BF}]/' ||
    fail "the commit message contains an em-dash or an emoji"
  review_base >/dev/null
  message_file="$(mktemp)"
  printf '%s\n' "$COMMIT_MESSAGE" > "$message_file"
  commit_msg_hook="$(GIT_CONFIG_PARAMETERS='' git rev-parse --path-format=absolute --git-path hooks/commit-msg)"
  if [ ! -x "$commit_msg_hook" ]; then
    rm -f "$message_file"
    fail "no commit-msg hook can run at $commit_msg_hook; check core.hooksPath with git config --show-origin core.hooksPath" 2
  fi
  if ! git hook run commit-msg -- "$message_file"; then
    rm -f "$message_file"
    fail "the commit-msg hook rejected the message"
  fi
  printf '%s' "$message_file"
}