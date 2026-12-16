# shellcheck shell=sh

steps_table=".bivvy/gate-steps.tsv"
gate_files=".bivvy scripts/bivvy-gate.sh scripts/bivvy-gate"

fail() {
  printf 'bivvy-gate: %s\n' "$1" >&2
  exit "${2:-1}"
}

repo_root() {
  git rev-parse --show-toplevel
}

records_dir() {
  dir="$(git rev-parse --path-format=absolute --git-common-dir)/bivvy-gate"
  mkdir -p "$dir"
  printf '%s' "$dir"
}

staged_tree() {
  tree="$(git write-tree)" || fail "could not read the staged code" 2
  [ -n "$tree" ] || fail "could not read the staged code" 2
  printf '%s' "$tree"
}

step_field() {
  table="$(git show ":$steps_table" 2>/dev/null)" || fail "$steps_table is not staged; stage it" 2
  value="$(printf '%s\n' "$table" | awk -F '\t' -v step="$1" -v field="$2" '$1 == step { print $field; found = 1 } END { if (!found) exit 1 }')" ||
    fail "unknown gate step: $1" 2
  printf '%s' "$value"
}

step_inputs() {
  step_field "$1" 3
}

step_requires() {
  step_field "$1" 2 | tr ',' ' '
}

all_steps() {
  table="$(git show ":$steps_table")" || fail "$steps_table is not staged" 2
  printf '%s\n' "$table" | awk -F '\t' '{ print $1 }'
}

append_record() {
  printf '%s\n' "$2" >> "$(records_dir)/$1"
}

has_record() {
  grep -qxF "$2" "$(records_dir)/$1" 2>/dev/null
}

staged_diff() {
  git -c core.quotePath=false diff --cached -U0 --no-color --no-ext-diff --text --no-textconv \
    --src-prefix=a/ --dst-prefix=b/ "$(review_base)"
}

staged_paths() {
  git -c core.quotePath=false diff --cached --name-only --diff-filter=ACMRT "$(review_base)"
}

added_lines() {
  diff_file="$(mktemp)"
  if ! staged_diff > "$diff_file"; then
    rm -f "$diff_file"
    return 2
  fi
  status=0
  perl -ne '
    if (/^diff --git /) { $header = 1; undef $file; next }
    if ($header) {
      if (/^\+\+\+ (?:b\/(.*?)\t?|\/dev\/null)$/) { $file = $1; next }
      die "could not read the diff header: $_" if /^\+\+\+ /;
      if (/^@@ -\S+ \+(\d+)/) { $header = 0; $line = $1 }
      next;
    }
    if (/^@@ -\S+ \+(\d+)/) { $line = $1; next }
    if (/^\+/ && defined $file) { my $text = substr($_, 1); chomp $text; print "$file\t", $line++, "\t$text\n" }
  ' "$diff_file" || status=$?
  rm -f "$diff_file"
  return "$status"
}