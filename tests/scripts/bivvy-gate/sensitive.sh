#!/bin/sh
set -u

# shellcheck source=tests/scripts/bivvy-gate/support/fixtures.sh
. "$(dirname "$0")/support/fixtures.sh"

test_sensitive() {
  new_repo sensitive
  COMMIT_MESSAGE="$(printf 'Add a value\n\nAdds a value.')"
  export COMMIT_MESSAGE
  stage_line src/lib.rs 'pub const E: &str = "someone@example.com";'
  expect_status "an example.com address passes" pass sensitive-info
  stage_line src/lib.rs "pub const P: &str = \"$HOME/notes\";"
  expect_status "the home folder fails" fail sensitive-info
  reset_repo
  real_email="jane.doe@g""mail.com"
  stage_line src/lib.rs "pub const E: &str = \"$real_email\";"
  expect_status "a real email fails" fail sensitive-info
  reset_repo
  stage_line src/lib.rs 'pub const H: &str = "box.stub-tailnet.ts.net";'
  expect_status "the tailnet name fails" fail sensitive-info
  reset_repo
  stage_line src/lib.rs 'pub const H: &str = "mybox.tailnet.ts.net";'
  expect_status "a fixture tailnet name passes" pass sensitive-info
  reset_repo
  stage_line src/lib.rs 'pub const T: &str = "stub_secret_abc";'
  expect_status "a secret fails" fail sensitive-info
  expect_output "the secret finding names the file and line" "src/lib.rs:4: stub-rule"
  reset_repo
  printf 'X=1\n' > .env
  git add -f .env
  expect_status "a .env file fails" fail sensitive-info
  reset_repo
  printf '\211PNG\r\n\032\nxxxxeXIfxxxx' > shot.png
  git add shot.png
  expect_status "a PNG with EXIF fails" fail sensitive-info
  reset_repo
  printf '\211PNG\r\n\032\nIHDRIDAT' > clean.png
  git add clean.png
  expect_status "a PNG without metadata passes" pass sensitive-info
  unset COMMIT_MESSAGE
}

test_sensitive_files() {
  new_repo sensitive-files
  COMMIT_MESSAGE="$(printf 'Add files\n\nAdds files.')"
  export COMMIT_MESSAGE
  STUB_TAILSCALE_EMPTY=1 expect_status "missing tailnet details with no cache fail" fail sensitive-info
  expect_output "the missing details are named" "could not collect this machine's details"
  expect_status "the tailnet details are cached once available" pass sensitive-info
  STUB_TAILSCALE_EMPTY=1 expect_status "the cached tailnet details are used when tailscale returns nothing" pass sensitive-info
  mkdir -p archive-source
  printf 'x\n' > archive-source/a.txt
  tar -cf owned.tar -C archive-source a.txt
  git add owned.tar
  expect_status "an archive that records the local username fails" fail sensitive-info
  expect_output "the archive entry is named" "owned.tar (archive entry)"
  reset_repo
  mkdir -p archive-source
  printf 'x\n' > archive-source/a.txt
  tar --uid 0 --gid 0 --uname "" --gname "" -cf clean.tar -C archive-source a.txt
  git add clean.tar
  expect_status "an archive with owners cleared passes" pass sensitive-info
  reset_repo
  printf 'not an archive' > broken.tgz
  git add broken.tgz
  expect_status "an unreadable archive fails" fail sensitive-info
  reset_repo
  printf '%%PDF-1.4\n<< /Author (Someone) >>\n' > paper.pdf
  git add paper.pdf
  expect_status "a PDF with an author fails" fail sensitive-info
  reset_repo
  printf '\377\330\377\341xxExif\000\000rest' > photo.jpg
  git add photo.jpg
  expect_status "a JPEG with EXIF fails" fail sensitive-info
  reset_repo
  printf 'x\n' > 'quote"name.txt'
  git add 'quote"name.txt'
  expect_status "a file name git has to quote fails" fail sensitive-info
  expect_output "the change is refused rather than skipped" "bivvy-gate:"
  unset COMMIT_MESSAGE
}

test_sensitive
test_sensitive_files
finish