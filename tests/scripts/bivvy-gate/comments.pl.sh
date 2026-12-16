#!/bin/sh
# shellcheck disable=SC2016
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

tokenize() {
  printf '%s\n' "$2" > "$work_root/tokenize-input"
  : > "$work_root/added.tsv"
  line=1
  while IFS= read -r text; do
    printf '%s\t%s\t%s\n' "$1" "$line" "$text" >> "$work_root/added.tsv"
    line=$((line + 1))
  done < "$work_root/tokenize-input"
  mkdir -p "$(dirname "$1")"
  cp "$work_root/tokenize-input" "$1"
  git add "$1"
  perl scripts/bivvy-gate/comments.pl < "$work_root/added.tsv" > "$work_root/out" 2>&1
}

expect_flagged() {
  if [ "$(wc -l < "$work_root/out" | tr -d ' ')" = "$2" ]; then
    passed=$((passed + 1))
  else
    record_failure "$1 (expected $2 flagged lines)"
  fi
}

test_tokenizer() {
  new_repo tokenizer
  tokenize src/a.rs 'let a = "x // y";
let b = r#"
// inside raw
"#;
let c = 1; // real'
  expect_flagged "Rust strings are skipped and a trailing comment is found" 1
  tokenize src/b.ts 'const r = /\/\//g;
const t = `
// inside template
`;
/* block
   comment */'
  expect_flagged "TypeScript regex and template are skipped and both block lines are found" 2
  tokenize src/c.sql "select '-- not' from t;
-- real"
  expect_flagged "SQL strings are skipped" 1
  tokenize src/d.tla 'x == 1 \\* real
y == "\\* not"'
  expect_flagged "TLA+ strings are skipped" 1
  tokenize src/e.html '<p>a</p>
<!-- one
two -->'
  expect_flagged "an HTML comment over two lines flags both" 2
  tokenize src/f.pl '#!/usr/bin/perl
my $text = "a # b";
print $text; # note
=pod
documentation
=cut
print "done";'
  expect_flagged "Perl keeps the shebang and strings, and flags a comment and a POD block" 4
}

test_tokenizer
finish