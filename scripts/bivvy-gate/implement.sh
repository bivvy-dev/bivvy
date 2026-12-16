# shellcheck shell=sh

targeted_test_limit="${BIVVY_GATE_TARGETED_TEST_LIMIT:-50}"

format_code() {
  cargo fmt --all
}

run_targeted_tests() {
  [ -n "${TEST_FILTER:-}" ] || fail "name the tests to run: TEST_FILTER='<test name>' bivvy run -w targeted-tests. The commit workflow runs the full suite"
  case "$TEST_FILTER" in
    -*) fail "TEST_FILTER is a test name, not a cargo option" ;;
  esac
  set -- cargo test --all-features --locked
  case "${TEST_TARGET:-}" in
    "") ;;
    lib) set -- "$@" --lib ;;
    doc) set -- "$@" --doc ;;
    -*) fail "TEST_TARGET is lib, doc, or the name of an integration test target" ;;
    *) set -- "$@" --test "$TEST_TARGET" ;;
  esac
  listing="$("$@" "$TEST_FILTER" -- --list --format terse)" || fail "could not list the tests that match $TEST_FILTER"
  matched="$(printf '%s\n' "$listing" | grep -c ': test$' || true)"
  [ "$matched" -gt 0 ] || fail "no tests match $TEST_FILTER"
  [ "$matched" -le "$targeted_test_limit" ] ||
    fail "$matched tests match $TEST_FILTER, more than $targeted_test_limit; name fewer tests. The commit workflow runs the full suite"
  nubs queue run test -- "$@" "$TEST_FILTER"
}
