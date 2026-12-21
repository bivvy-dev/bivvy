# shellcheck shell=sh

generated_paths() {
  staged_paths | git check-attr --stdin --cached linguist-generated |
    awk -F': ' '$2 == "linguist-generated" && ($3 == "true" || $3 == "set") { print $1 }'
}

documentation_paths() {
  staged_paths | awk 'index($0, "docs/") == 1'
}

check_comments() {
  skipped="$(generated_paths; documentation_paths)"
  lines="$(added_lines)" || fail "could not read the staged change" 2
  found="$(printf '%s\n' "$lines" | GATE_SKIPPED="$skipped" perl "$gate_modules/comments.pl")" || fail "could not check the staged change for comments" 2
  [ -z "$found" ] || fail "the staged change adds comments, which bivvy does not allow apart from /// and //! rustdoc:
$found"
}