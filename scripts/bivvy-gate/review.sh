# shellcheck shell=sh

review_schema='{"type":"object","additionalProperties":false,"properties":{"verdict":{"type":"string","enum":["clean","changes_needed"]},"findings":{"type":"array","items":{"type":"object","additionalProperties":false,"properties":{"file":{"type":"string"},"line":{"type":"integer"},"summary":{"type":"string"},"fix":{"type":"string"}},"required":["file","line","summary","fix"]}}},"required":["verdict","findings"]}'
reviewer_tools="Read,Grep,Glob"
findings_status=10

review_prompt() {
  instructions="$(git show ":.bivvy/review.md")" || fail ".bivvy/review.md is not staged" 2
  [ -n "$instructions" ] || fail ".bivvy/review.md is empty" 2
  printf '%s\n' "$instructions"
  if amending; then
    printf '\n## This commit replaces the last commit\n\nThe change below is the whole combined commit, not only the newest edits.\n'
  fi
  printf '\n## Proposed commit message\n\n%s\n' "$COMMIT_MESSAGE"
  printf '\n## The staged change\n\nThe staged change is in %s. Read the whole file with the Read tool before you decide. Deleted files are listed by name only.\n' "$1"
}

verdict_field() {
  perl -MJSON::PP -e '
    local $/;
    my $data = eval { JSON::PP->new->decode(<STDIN>) } or exit 2;
    $data = $data->{structured_output} if ref $data eq "HASH" && exists $data->{structured_output};
    ref $data eq "HASH" && defined $data->{verdict} or exit 2;
    my $clean = $data->{verdict} eq "clean" && !@{ $data->{findings} // [] };
    print $clean ? "clean" : "changes_needed", "\n";
    for my $finding (@{ $data->{findings} // [] }) {
      printf "- %s:%s: %s\n  Fix: %s\n", $finding->{file} // "?", $finding->{line} // "?", $finding->{summary} // "", $finding->{fix} // "";
    }
  '
}

show_review_result() {
  if verdict="$(verdict_field < "$1" 2>/dev/null)"; then
    case "$(printf '%s\n' "$verdict" | sed -n 1p)" in
      clean)
        printf '\nThe review is clean.\n'
        return 0
        ;;
      *)
        printf '\nThe review found changes to make:\n%s\n' "$(printf '%s\n' "$verdict" | sed '1d')"
        return "$findings_status"
        ;;
    esac
  fi
  printf '\nThe reviewer did not return a verdict. What it returned:\n'
  cat "$1" 2>/dev/null || printf '(nothing)\n'
  return 1
}

reviewer_pane() {
  reviewer="$1"
  work="$2"
  printf 'bivvy is reviewing the staged change with %s.\n' "$reviewer"
  status=0
  case "$reviewer" in
    claude)
      claude -p --output-format json --json-schema "$(cat "$work/schema.json")" --add-dir "$work" \
        --tools "$reviewer_tools" --allowedTools "$reviewer_tools" --strict-mcp-config --restricted \
        < "$work/prompt.md" > "$work/output.json" || status=$?
      ;;
    codex)
      codex exec --sandbox read-only --ephemeral --output-schema "$work/schema.json" -o "$work/output.json" - < "$work/prompt.md" || status=$?
      ;;
  esac
  if [ "$status" -ne 0 ]; then
    show_review_result "$work/output.json" || true
    printf '\nThe reviewer exited with status %s. Fix the problem shown above, then run the commit workflow again.\n' "$status"
    exit "$status"
  fi
  result=0
  show_review_result "$work/output.json" || result=$?
  exit "$result"
}

run_reviewer() {
  reviewer="${GATE_REVIEWER:-claude}"
  case "$reviewer" in
    claude | codex) ;;
    *) fail "GATE_REVIEWER must be claude or codex" 2 ;;
  esac
  work="$(mktemp -d)"
  if ! git -c core.quotePath=false diff --cached --no-color --no-ext-diff --irreversible-delete "$(review_base)" > "$work/staged.diff"; then
    rm -rf "$work"
    fail "could not read the staged change" 2
  fi
  review_prompt "$work/staged.diff" > "$work/prompt.md"
  printf '%s' "$review_schema" > "$work/schema.json"
  status=0
  if [ -n "${REX_BLOCK:-}" ] && command -v rex >/dev/null 2>&1; then
    # shellcheck disable=SC2016
    created="$(rex window new -s "$REX_BLOCK" "bivvy review" --focus=false \
      --env PATH --env CLAUDE_CONFIG_DIR --env CODEX_HOME -c "$PWD" --json \
      -- sh -c '{ sh scripts/bivvy-gate.sh reviewer-pane "$1" "$2"; printf "%s\n" "$?" > "$2/done.next"; } 2>&1 | tee "$2/pane.log"; mv "$2/done.next" "$2/done"' sh "$reviewer" "$work" 2>/dev/null)" || created=""
    block="$(printf '%s' "$created" | perl -MJSON::PP -e 'local $/; print JSON::PP->new->decode(<STDIN>)->{block_ids}[0] // ""' 2>/dev/null)" || block=""
    if [ -z "$block" ]; then
      (reviewer_pane "$reviewer" "$work") >&2 || status=$?
    else
      while [ ! -s "$work/done" ]; do
        if ! rex block inspect "$block" >/dev/null 2>&1; then
          printf '%s\n' 1 > "$work/done"
          break
        fi
        sleep 2
      done
      status="$(cat "$work/done")"
      rex block close "$block" >/dev/null 2>&1 || true
      if [ "$status" -ne 0 ] && [ "$status" -ne "$findings_status" ] && [ -s "$work/pane.log" ]; then
        cat "$work/pane.log" >&2
      fi
    fi
  else
    (reviewer_pane "$reviewer" "$work") >&2 || status=$?
  fi
  [ "$status" -ne "$findings_status" ] || status=0
  cat "$work/output.json" 2>/dev/null || true
  rm -rf "$work"
  return "$status"
}

review() {
  message_file="$(checked_message_file)"
  rm -f "$message_file"
  require_inputs_clean "."
  [ -n "$(git diff --cached --name-only "$(review_base)")" ] || fail "nothing is staged to review"
  tree="$(staged_tree)"
  key="$(step_key review "$tree")"
  output="$(run_reviewer)" || fail "the reviewer did not finish; see its output above" 2
  verdict="$(printf '%s' "$output" | verdict_field)" || fail "the reviewer's answer could not be read: $(printf '%s' "$output" | head -c 300)" 2
  printf '%s\n' "$verdict" > "$(records_dir)/review-$key.txt"
  require_inputs_clean "."
  [ "$(step_key review "$(staged_tree)")" = "$key" ] || fail "the staged code changed during the review; it was not recorded"
  case "$(printf '%s\n' "$verdict" | sed -n 1p)" in
    clean)
      append_record results "review $key"
      printf 'Review is clean.\n'
      ;;
    *)
      printf 'Review found changes to make:\n%s\n' "$(printf '%s\n' "$verdict" | sed '1d')" >&2
      exit 1
      ;;
  esac
}