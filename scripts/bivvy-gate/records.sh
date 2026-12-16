# shellcheck shell=sh

build_config_files="clippy.toml .clippy.toml .env"
minimum_free_kib="${BIVVY_GATE_MINIMUM_FREE_KIB:-41943040}"
build_output_cap_kib="${BIVVY_GATE_BUILD_OUTPUT_CAP_KIB:-31457280}"

review_key() {
  base="$(review_base)"
  message="$(printf '%s' "$COMMIT_MESSAGE" | git hash-object --stdin)"
  printf '%s-%s-%s' "$1" "$base" "$message"
}

inputs_key() {
  tree="$1"
  inputs="$2"
  if [ "$inputs" = "." ]; then
    printf '%s' "$tree"
    return
  fi
  # shellcheck disable=SC2086
  listing="$(git ls-tree "$tree" -- $inputs $gate_files)" || fail "could not list the inputs" 2
  [ -n "$listing" ] || fail "could not list the inputs" 2
  printf '%s\n' "$listing" | git hash-object --stdin
}

step_key() {
  if [ "$1" = "review" ]; then
    review_key "$2"
  else
    inputs_key "$2" "$(step_inputs "$1")"
  fi
}

step_passed() {
  has_record results "$1 $(step_key "$1" "$2")"
}

require_inputs_clean() {
  if [ "$1" = "." ]; then
    set -- ":/"
  else
    # shellcheck disable=SC2086
    set -- $1 $gate_files
  fi
  git diff --quiet -- "$@" || fail "unstaged edits in the files this step reads; stage or discard them first"
  untracked="$(git ls-files --others --exclude-standard -- "$@")"
  [ -z "$untracked" ] || fail "untracked files in the files this step reads: $untracked"
}

require_no_uncommitted_build_config() {
  # shellcheck disable=SC2086
  untracked_config="$(git ls-files --others -- $build_config_files)"
  [ -z "$untracked_config" ] || fail "build scripts or lint read these files, which are not committed; move them aside while the gate runs: $untracked_config"
}

require_steps_passed() {
  tree="$1"
  shift
  for required in "$@"; do
    step_passed "$required" "$tree" || fail "$required has not passed on the current files"
  done
}

build_resources() {
  wrapper_configured=false
  case "${RUSTC_WRAPPER:-}" in
    *sccache) wrapper_configured=true ;;
  esac
  for config in "${CARGO_HOME:-$HOME/.cargo}/config.toml" .cargo/config.toml; do
    if [ -f "$config" ] && grep -Eq '^[[:space:]]*rustc-wrapper[[:space:]]*=.*sccache' "$config"; then
      wrapper_configured=true
    fi
  done
  [ "$wrapper_configured" = true ] || fail "sccache is not set as the rustc wrapper; add rustc-wrapper to ~/.cargo/config.toml"
  sccache --show-stats >/dev/null || fail "sccache is not working"
  if [ -d target ] && [ "$(du -sk target | awk '{ print $1 }')" -gt "$build_output_cap_kib" ]; then
    cargo clean
  fi
  free_kib="$(df -Pk . | awk 'NR == 2 { print $4 }')"
  [ "$free_kib" -ge "$minimum_free_kib" ] || fail "less than 40 GiB of disk is free"
}

builds_rust() {
  case "$1" in
    lint-check | build-check | release-build | test-suite | doc-tests) return 0 ;;
  esac
  return 1
}

run_recorded() {
  step="$1"
  shift
  [ "${1:-}" = "--" ] && shift
  [ $# -gt 0 ] || fail "no command given for $step" 2
  inputs="$(step_inputs "$step")"
  require_inputs_clean "$inputs"
  tree="$(staged_tree)"
  # shellcheck disable=SC2046
  require_steps_passed "$tree" $(step_requires "$step")
  key="$(step_key "$step" "$tree")"
  if builds_rust "$step"; then
    require_no_uncommitted_build_config
    build_resources
  fi
  "$@"
  require_inputs_clean "$inputs"
  [ "$(step_key "$step" "$(staged_tree)")" = "$key" ] ||
    fail "the files $step reads changed while it ran; its result was not recorded"
  append_record results "$step $key"
}