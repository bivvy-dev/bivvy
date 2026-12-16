# shellcheck shell=sh
# shellcheck disable=SC2016

unset GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT
repo_root_dir="$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
work_root="$(mktemp -d)"
stubs="$work_root/stubs"
passed=0
failed=0

cleanup() {
  rm -rf "$work_root"
}

write_stub() {
  printf '%s\n' "$2" > "$stubs/$1"
  chmod +x "$stubs/$1"
}

make_stubs() {
  mkdir -p "$stubs"
  write_stub cargo '#!/bin/sh
printf "%s\n" "$*" >> "$STUB_LOG"
case " $* " in
  *" --list "*)
    count=0
    while [ "$count" -lt "${STUB_TEST_COUNT:-3}" ]; do
      count=$((count + 1))
      printf "module::test_%s: test\n" "$count"
    done
    exit "${STUB_LIST_STATUS:-0}"
    ;;
esac
if [ -n "${STUB_EDIT_FILE:-}" ]; then printf "edit\n" >> "$STUB_EDIT_FILE"; fi
exit "${STUB_CARGO_STATUS:-0}"'
  write_stub rex '#!/bin/sh
printf "rex %s\n" "$*" >> "$STUB_LOG"
case "$1 $2" in
  "window new")
    [ -z "${STUB_REX_FAIL:-}" ] || exit 1
    directory="."
    while [ $# -gt 0 ] && [ "$1" != "--" ]; do
      if [ "$1" = "-c" ]; then directory="$2"; fi
      shift
    done
    shift
    : > "$STUB_LOG.block"
    if [ -z "${STUB_REX_CLOSED:-}" ]; then
      (cd "$directory" && "$@" > /dev/null 2>&1) &
    else
      rm -f "$STUB_LOG.block"
    fi
    printf "%s\n" "{\"block_ids\":[\"stub-block\"]}"
    ;;
  "block inspect") [ -e "$STUB_LOG.block" ] ;;
  "block close") rm -f "$STUB_LOG.block" ;;
esac'
  write_stub codex '#!/bin/sh
cat > /dev/null
output=""
while [ $# -gt 0 ]; do
  if [ "$1" = "-o" ]; then output="$2"; fi
  shift
done
case "${STUB_REVIEW:-clean}" in
  clean) printf "%s\n" "{\"verdict\":\"clean\",\"findings\":[]}" > "$output" ;;
  *) printf "%s\n" "{\"verdict\":\"changes_needed\",\"findings\":[{\"file\":\"a.rs\",\"line\":1,\"summary\":\"bad\",\"fix\":\"fix\"}]}" > "$output" ;;
esac'
  write_stub sccache '#!/bin/sh
exit "${STUB_SCCACHE_STATUS:-0}"'
  write_stub nubs '#!/bin/sh
printf "nubs %s\n" "$*" >> "$STUB_LOG"
while [ $# -gt 0 ] && [ "$1" != "--" ]; do shift; done
shift
exec "$@"'
  write_stub tailscale '#!/bin/sh
if [ -n "${STUB_TAILSCALE_EMPTY:-}" ]; then printf "{}\n"; exit 0; fi
printf "%s\n" "{\"MagicDNSSuffix\":\"stub-tailnet.ts.net\",\"TailscaleIPs\":[\"100.100.100.100\"],\"Self\":{\"DNSName\":\"stub-host.stub-tailnet.ts.net.\"}}"'
  write_stub claude '#!/bin/sh
cat > "$STUB_REVIEW_PROMPT"
printf "%s\n" "$*" > "$STUB_REVIEW_ARGS"
change="$(sed -n "s/^The staged change is in \(.*\)\. Read the whole file.*/\1/p" "$STUB_REVIEW_PROMPT")"
if [ -n "$change" ]; then cp "$change" "$STUB_REVIEW_PROMPT.diff"; fi
case "${STUB_REVIEW:-clean}" in
  clean) printf "%s\n" "{\"structured_output\":{\"verdict\":\"clean\",\"findings\":[]}}" ;;
  findings) printf "%s\n" "{\"structured_output\":{\"verdict\":\"changes_needed\",\"findings\":[{\"file\":\"a.rs\",\"line\":1,\"summary\":\"bad\",\"fix\":\"fix\"}]}}" ;;
  clean-with-findings) printf "%s\n" "{\"structured_output\":{\"verdict\":\"clean\",\"findings\":[{\"file\":\"a.rs\",\"line\":1,\"summary\":\"bad\",\"fix\":\"fix\"}]}}" ;;
  garbage) printf "%s\n" "looks fine to me" ;;
esac'
  write_stub gitleaks '#!/bin/sh
report=""
while [ $# -gt 0 ]; do
  if [ "$1" = "--report-path" ]; then report="$2"; fi
  shift
done
line="$(grep -n "stub_secret_[A-Za-z0-9]" | cut -d: -f1 | sed -n 1p)"
if [ -n "$line" ]; then
  printf "%s\n" "[{\"StartLine\":$line,\"RuleID\":\"stub-rule\"}]" > "$report"
  exit 1
fi
printf "[]\n" > "$report"
exit 0'
}

new_repo() {
  repo="$work_root/repo-$1"
  mkdir -p "$repo/scripts" "$repo/.bivvy" "$repo/src" "$repo/hooks"
  printf '#!/bin/sh\nexit 0\n' > "$repo/hooks/commit-msg"
  chmod +x "$repo/hooks/commit-msg"
  cd "$repo" || exit 1
  git init -q -b main
  git config user.email gate@example.com
  git config user.name "Gate Test"
  git config core.hooksPath "$repo/hooks"
  cp "$repo_root_dir/scripts/bivvy-gate.sh" scripts/bivvy-gate.sh
  cp -R "$repo_root_dir/scripts/bivvy-gate" scripts/bivvy-gate
  printf 'Review the staged change.\n' > .bivvy/review.md
  printf 'pub fn value() -> u32 {\n    1\n}\n' > src/lib.rs
  printf '[package]\nname = "foo"\nversion = "0.1.0"\nedition = "2021"\n' > Cargo.toml
  printf 'format-check\t\tsrc Cargo.toml\ntest-suite\tformat-check\tsrc Cargo.toml\n' > .bivvy/gate-steps.tsv
  git add -A
  git commit -q -m "Start the fixture"
}

gate() {
  mkdir -p "$work_root/cargo-home"
  env -u REX_BLOCK ${GATE_TEST_REX_BLOCK:+REX_BLOCK="$GATE_TEST_REX_BLOCK"} BIVVY_GATE_MINIMUM_FREE_KIB="${BIVVY_GATE_MINIMUM_FREE_KIB:-0}" RUSTC_WRAPPER="${GATE_TEST_RUSTC_WRAPPER-$stubs/sccache}" CARGO_HOME="$work_root/cargo-home" PATH="$stubs:$PATH" STUB_LOG="$work_root/stub.log" STUB_REVIEW_PROMPT="$work_root/review-prompt" STUB_REVIEW_ARGS="$work_root/review-args" sh scripts/bivvy-gate.sh "$@" > "$work_root/out" 2>&1
}

record_failure() {
  failed=$((failed + 1))
  printf 'FAIL: %s\n' "$1"
  cat "$work_root/out"
}

expect_status() {
  description="$1"
  expected="$2"
  shift 2
  status=0
  gate "$@" || status=$?
  if { [ "$expected" = pass ] && [ "$status" -eq 0 ]; } || { [ "$expected" = fail ] && [ "$status" -ne 0 ]; }; then
    passed=$((passed + 1))
  else
    record_failure "$description (expected $expected, got status $status)"
  fi
}

expect_output() {
  if grep -q -- "$2" "$work_root/out"; then
    passed=$((passed + 1))
  else
    record_failure "$1 (output lacks $2)"
  fi
}

stage_line() {
  printf '%s\n' "$2" >> "$1"
  git add "$1"
}

reset_repo() {
  git reset -q --hard HEAD
  git clean -fdqx -e hooks
}

expect_equal() {
  if [ "$2" = "$3" ]; then
    passed=$((passed + 1))
  else
    record_failure "$1 (expected $3, got $2)"
  fi
}

pass_every_step() {
  STUB_REVIEW=clean gate review || record_failure "review for $1"
  gate run format-check -- cargo fmt --all -- --check || record_failure "format for $1"
  gate run test-suite -- cargo test || record_failure "crate tests for $1"
}

finish() {
  printf '%s passed, %s failed\n' "$passed" "$failed"
  [ "$failed" -eq 0 ]
}

trap cleanup EXIT
make_stubs