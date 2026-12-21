#!/bin/sh
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

test_comments() {
  new_repo comments
  stage_line src/lib.rs 'pub const URL: &str = "https://example.com/a";'
  COMMIT_MESSAGE=x expect_status "a URL in a Rust string is not a comment" pass comments
  stage_line src/lib.rs 'pub fn f() -> u32 { 2 } // explain'
  COMMIT_MESSAGE=x expect_status "a Rust line comment fails" fail comments
  expect_output "the comment finding names the file" "src/lib.rs"
  reset_repo
  printf '#!/bin/sh\n# shellcheck disable=SC2086\necho "a # b"\n' > scripts/tool.sh
  git add scripts/tool.sh
  COMMIT_MESSAGE=x expect_status "a shebang, a directive and a hash in a string pass" pass comments
  stage_line scripts/tool.sh '# a note'
  COMMIT_MESSAGE=x expect_status "a shell comment fails" fail comments
  reset_repo
  printf 'echo hi <# not powershell\n' > scripts/other.sh
  git add scripts/other.sh
  COMMIT_MESSAGE=x expect_status "a shell file with <# is not read as PowerShell" pass comments
  printf '<# block #>\n' > scripts/tool.ps1
  git add scripts/tool.ps1
  COMMIT_MESSAGE=x expect_status "a PowerShell block comment fails" fail comments
  reset_repo
  printf 'gen.rs linguist-generated\n' > .gitattributes
  printf 'pub fn g() {} // generated\n' > gen.rs
  git add .gitattributes gen.rs
  COMMIT_MESSAGE=x expect_status "a file marked linguist-generated is skipped" pass comments
  printf 'gen.rs linguist-generated=true\n' > .gitattributes
  git add .gitattributes
  COMMIT_MESSAGE=x expect_status "a file marked linguist-generated=true is skipped" pass comments
  printf '<div><!-- note --></div>\n' > page.html
  git add page.html
  COMMIT_MESSAGE=x expect_status "an HTML comment fails" fail comments
}

test_multiline_strings() {
  new_repo multiline
  printf '%s\n' 'pub const DOC: &str = "first line' '    https://example.com/a // not a comment' '    last line";' 'pub const RAW: &str = r#"' 'see https://example.com/b' '/* not a comment either */' '"#;' >> src/lib.rs
  git add src/lib.rs
  COMMIT_MESSAGE=x expect_status "URLs and slashes inside multi-line Rust strings are not comments" pass comments
  printf '%s\n' 'const page = `' '  https://example.com/c' '`;' > page.ts
  git add page.ts
  COMMIT_MESSAGE=x expect_status "a URL inside a multi-line template string is not a comment" pass comments
  printf '%s\n' "const safe = name.replace(/\\//g, '_');" > slash.ts
  git add slash.ts
  COMMIT_MESSAGE=x expect_status "a JavaScript regular expression with slashes is not a comment" pass comments
  printf '%s\n' 'cat <<EOF' '# heading inside a heredoc' 'EOF' 'echo "line one' '# inside a string"' > scripts/doc.sh
  git add scripts/doc.sh
  COMMIT_MESSAGE=x expect_status "hashes inside a heredoc or a multi-line string are not comments" pass comments
  printf '%s\n' 'pub fn after() -> u32 {' '    /* real' '       comment */' '    1' '}' >> src/lib.rs
  git add src/lib.rs
  COMMIT_MESSAGE=x expect_status "a real multi-line block comment fails" fail comments
  expect_output "every line of the block comment is reported" "src/lib.rs:.*comment \*/"
}

test_rustdoc() {
  new_repo rustdoc
  printf '%s\n' '//! Module documentation.' '/// Documents the function.' 'pub fn documented() -> u32 { 4 }' >> src/lib.rs
  git add src/lib.rs
  COMMIT_MESSAGE=x expect_status "rustdoc comments pass" pass comments
  stage_line src/lib.rs '//// four slashes'
  COMMIT_MESSAGE=x expect_status "four slashes are not rustdoc and fail" fail comments
  expect_output "the four-slash comment is named" "src/lib.rs:.*four slashes"
}

test_documentation() {
  new_repo documentation
  mkdir -p docs/reference config
  printf 'settings:\n  # Machine-wide run slots\n  parallel: true\n' > docs/reference/x.yml
  git add docs/reference/x.yml
  COMMIT_MESSAGE=x expect_status "comments in a staged file under docs/ are skipped" pass comments
  printf 'settings:\n  # a note\n  parallel: true\n' > config/x.yml
  git add config/x.yml
  COMMIT_MESSAGE=x expect_status "comments in a staged YAML file outside docs/ fail" fail comments
  expect_output "the finding names the YAML file outside docs/" "config/x.yml:2: .*# a note"
  reset_repo
  printf 'settings:\n  # a note\n' > notdocs.yml
  mkdir -p src/docs
  printf 'pub fn h() {} // nested\n' > src/docs/mod.rs
  git add notdocs.yml src/docs/mod.rs
  COMMIT_MESSAGE=x expect_status "only the top-level docs/ folder is skipped" fail comments
  expect_output "a docs folder below the top level is still checked" "src/docs/mod.rs:1:"
  expect_output "a file whose name starts with docs is still checked" "notdocs.yml:2:"
}

test_comments
test_documentation
test_multiline_strings
test_rustdoc
finish