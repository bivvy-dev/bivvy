# Rules

1. Put tests where each language's conventional layout puts them. Not every file needs its own test file; test each behavior where it fits best.
    - Rust: unit tests live with the code they test, in a `#[cfg(test)] mod tests` block at the end of the module, or in a separate `tests.rs` file that the module declares with `#[cfg(test)] mod tests;` when the tests are long. That file goes in the module's folder: `src/foo/tests.rs` for `src/foo/mod.rs`, and `src/bar/tests.rs` for `src/bar.rs`. Crate roots (`src/lib.rs`, `src/main.rs` and files in `src/bin/`) and modules loaded with `#[path]` keep their tests inline. Tests that drive the built binary, servers, browsers, or golden fixtures, or that exercise several modules through the public API, are modules of a single integration test crate per package, `tests/integration/main.rs` in the package's folder, with shared helpers in `tests/support/`. Do not create other test crates, whether as top-level `.rs` files under a `tests/` folder or as `[[test]]` entries, because Cargo builds each one as a separate test binary. The exceptions keep or get their own test crate: a test that changes process-wide state other tests could depend on, such as environment variables; a test that uses `harness = false`; and a test crate that CI or a script runs by name with `--test`, which keeps its name and is where new tests that need that CI step go. If `Cargo.toml` sets `autotests = false`, every test crate needs a `[[test]]` entry, or it never runs. Where existing tests still follow an older layout, such as a separate unit test crate or one test crate per code file, put new tests in this layout instead of extending the old one.
    - JavaScript and TypeScript: follow the convention the project's test runner already uses, either `*.test.ts` files next to the code or a `tests/` folder that follows the source layout.
    - Python: tests live under `tests/` as `test_*.py` files, written for the test runner the project already uses, such as pytest or unittest. With unittest discovery, every folder under `tests/` needs an `__init__.py`, or its tests never run.
    - Go: tests live next to the code as `*_test.go` files.
    - Any other language: follow that language's standard test layout.
2. Everything should be unit tested, testing both happy and sad paths. Most code should be tested with integration tests. The application should have system tests for its key workflows.
3. Avoid monolithic files and large functions. Always break code up into smaller, more maintainable, more testable functions. If you don't know how the code should be organized, reference a well established codebase on GitHub that uses the same or a similar tech stack. Do not reference any codebases that are less than 3 years old.
4. Make proper use of mocks, stubs, and fixtures in your tests. Always have a QA agent review your tests for quality before running them.
5. Use proper error handling and logging throughout the application. Errors and logs must never include secret values.
6. Always use descriptive names for functions, types, variables, etc.
7. Do not leave comments in code. See the Comments section.
8. Make a single commit once all of the work is complete. The commit must include accompanying tests for the code included in it, and must pass the Commit gate section below. The commit must be fully "green".
9. Never treat a failing test suite, a linter warning or failure, a build warning or failure, etc. as someone else's problem. Always take ownership over any failing tests, lint warning or errors, build failures or errors, etc., and fix them as part of your work.
10. NEVER alter this file.
11. For frontend/UI work, always create a prototype first and get it approved before implementing.
12. The frontend should be built using the approved design system and design tokens. Create proposals for any deviations from the design system that are deemed necessary. Present them to the user for approval.
13. For frontend work:
    - any style that is reused across more than 3 elements should be extracted into a shared class or token
    - any element or component with a large, repeated set of inline style declarations should be assigned a named class
14. Never add dependencies without explicit approval. Evaluate every library for maintenance status, licensing, security history, and compatibility before adopting it.

# Code quality

1. Code must be self-documenting through descriptive names, small focused functions, and clear module boundaries. If code needs a comment to be understood, rewrite the code.
2. Use explicit, typed models for structured data. Do not pass structured data around as untyped strings where a typed model fits.
3. Keep functions focused on one responsibility. Split a function when it does more than one thing, and split a file when it holds more than one cohesive concern.
4. Extract shared logic into a single function or module once it appears in a third place. Two copies may stay separate.
5. Handle every failure explicitly. Do not suppress or silently ignore errors.
6. Remove dead code, unused imports, unused dependencies, and unused parameters rather than leaving them in place.
7. Code must pass the project's formatter and linter, with warnings treated as errors.

# Comments

1. Never write comments in code, apart from `///` and `//!` rustdoc in Rust files. This includes inline comments, block comments, license headers, commented-out code, TODOs, FIXMEs, and notes about decisions or development history.
2. Before every commit, inspect the staged diff and remove any added comment. Language attributes, directives, and decorators are not comments and must stay.
3. If you touch code that already contains comments, remove those comments as part of your work.
4. If code is incomprehensible without a comment, rewrite the code. A comment is never a substitute for clear code.

# Sensitive information check

Run this check before every commit, covering staged file contents, file names, and file metadata.

1. No personally identifiable information. This includes names, email addresses, phone numbers, postal addresses, account identifiers, employer details, and anything else that identifies the user or another real person.
2. No hints of the local system. This includes absolute paths such as `/Users/<name>/...`, usernames, hostnames, machine identifiers, IP addresses, internal network names, tailnet names, and shell history.
3. No secrets in plaintext, ever. This includes API keys, tokens, passwords, private keys, certificates with private material, connection strings with credentials, `.env` contents, and session cookies. Tests and fixtures must use synthetic values that are clearly fake.
4. Strip metadata from images, PDFs, and other files before committing them, wherever the tool allows. Metadata includes EXIF, GPS location, camera and device details, author fields, software fields, and timestamps. Verify the result with a metadata inspection tool.
5. Never stage files that match local-only or secret patterns, such as `.env` files and anything under `local` directories.
6. If the check finds a problem, do not commit. Remove the problem and check again. If it is unclear whether something is sensitive, ask the user before committing.

# Commit gate

Every commit goes through bivvy. Never run `git commit` yourself. Never run the full test suite, the linter, the build or a reviewer as a separate step for a commit.

1. Stage exactly the changes that belong in the commit.
2. Start the commit workflow with your commit message:

```sh
COMMIT_MESSAGE='<subject>

<body>' bivvy run -w commit
```

The workflow runs these steps in order:
1. a check of the commit message
2. the Comments and Sensitive information checks above, on the staged change and the message
3. a review of the staged change and the message
4. the format check, lint with warnings as errors, the build, and the release build
5. the test suite, which must cover at least 90% of lines, and the doc tests

When everything has passed on the staged files, bivvy makes the commit with your message. A step whose files already passed, in this worktree or any other, is skipped.

If your branch's last commit isn't on main yet, bivvy folds your change into that commit instead of making a new one. The message check says which it will do. Either way, give the message the whole commit should have.

If the run stops, fix what it names, stage the fix, and run the same command again. Review findings come with the file, line and fix for each. Passes recorded before the stop still count for files that haven't changed.

# Testing while implementing

1. While writing or fixing code, run only the individual tests that cover the code being changed. Run them through bivvy, naming them in `TEST_FILTER`:

```sh
TEST_FILTER='<test name>' bivvy run -w targeted-tests
```

   To run them in only one test target, also set `TEST_TARGET` to `lib`, `doc`, or the name of an integration test target.
2. Format code with `bivvy run -w format`.
3. Never run `cargo fmt`, `cargo test`, `cargo clippy`, `cargo build` or `cargo llvm-cov` yourself. Use the workflows above while you work, and the commit workflow for everything else.
4. Never run the full test suite or coverage yourself. The commit workflow runs the test suite with coverage, and skips it when its files already passed.
5. These rules override any skill, plan, or agent-written prompt that asks for more test runs. A direct request from the user takes precedence. Give subagents these rules verbatim - never summarize.

# Commit history

## Order of work

1. Do the work, running only the corresponding individual tests as you go.
2. Before any commit or amend, make sure your branch is up to date with the repo's main branch. Run `git fetch`, then `git rebase --autostash origin/main`, using the repo's remote and main branch names. This can report success and still leave conflicts, so check `git status`. Resolve any remaining conflicts interactively before you run the commit workflow.
3. Stage your changes and run the commit workflow from the Commit gate section. Fix what it reports until it makes the commit.
4. Wait for user review and approval.
5. Push and watch. Where the repo's CI runs on branch pushes, let it run any sign-off check that is still missing.

## Rules

1. Make a single commit once all of the work is complete, with its code, tests, and any user documentation required. Give it a descriptive subject line in imperative format, and in the body list what it accomplishes and what it contains.
2. Any code that fixes or alters code that is not yet on `origin/main` must be amended into that commit, so the branch never carries a separate fix commit. The commit workflow does this, as the Commit gate section says. Never rewrite a commit that is already on `origin/main`.
3. Stage only the changes that belong to you and your work, and confirm nothing else is staged before you commit. Never use `git add *` or similar.
4. Flag work outside the agreed scope to the user, and wait for them to expand the scope before doing it. Fixes to the change under review are in scope.
5. When resolving a conflict, compare what both sides do and why. Never favor a side by default or in advance, including `main`. When both changes can work together, combine them and keep test coverage for both changes. Ask the user, and show the difference, if a choice would discard behavior or someone's work, or if the intent or right resolution is unclear. Passing tests do not prove nothing was lost, because dropping code can also drop its tests.
6. Keep history linear. Rebase instead of creating merge commits.
7. To push rewritten commits, use `--force-with-lease --force-if-includes` so you do not overwrite pushed work that your branch does not include. Never use `--force`.
8. Merge into `main` only when the branch is rebased on the latest `origin/main`, the commit being merged has passed the Commit gate, and every sign-off check has passed on the final files. A passing local or CI result for the same files counts.
9. These rules override any skill, plan, or agent-written prompt that conflicts with them. A direct request from the user takes precedence. Never answer conflict, scope, or history rewrite questions yourself, including while the user is away. Wait for the answer. A skill that handles conflicts must use the same test for asking the user as the conflict rule. Give subagents these rules verbatim - never summarize.
10. In a repo with no remote, skip the fetch and use the local `main` branch wherever these rules say `origin/main`. When working directly on `main` in such a repo, instead of the `origin/main` limits on rewriting: amend only commits made for the current task, as rule 2 describes, and ask before rewriting any other.

# Documentation

1. This repo has exactly one type of documentation: user-facing documentation.
2. User-facing documentation is instructional guidance on how to use the product. Write it from the user's perspective, one task at a time.
3. Never write documentation that explains infrastructure, code, architecture, internal systems, or the components that power the product. That knowledge belongs in `modelkit` models and in the code itself, not in documentation.
4. Use plain language and avoid jargon. If a technical term cannot be avoided, explain it in plain words the first time it appears.
5. Keep documentation short. Use short steps, short sentences, and one task per section.
6. Put every command in its own code block. Never place more than one command in a single code block, even when the steps are sequential. Introduce each command with a sentence that says what it does.

# Reporting

1. Every agent must print a debrief when it stops, whether the work is finished or not.
2. The debrief is written in plain English and uses short bullet points and tables to communicate at a high level. It must cover:
    - What was completed.
    - The current state of the work.
    - What was not completed.
    - Anything holding up the work from being completed.
3. The blockers section is the only place that uses a bordered callout. Put a line of `=======================================================================================` before and after the blocker text.
4. Use the bordered blockers section only for a real blocker or for something that truly needs human attention. Never use it for suggestions, ideas, observations, or anything else. Put those in the normal debrief text.

# Execution

1. Set a timeout on every command you run. Choose a timeout that fits the command's expected duration. Treat a timeout as a failure to investigate, not a reason to rerun the command blindly.
2. When you start a subagent, set a recurring timer that checks on it, such as a scheduled wakeup. At each check, confirm the subagent is not stuck and is still on track toward its task. Stop or redirect it if it is not.
3. Never leave processes running that do not need to be running. Stop servers, watchers, background jobs, and subagents as soon as their purpose is finished.
4. Always clean up after yourself. Before you stop, remove the temporary files, scratch directories, and other artifacts you created, and stop any processes you started.

# Additional Details

Supplementary details for this repo are listed below.

## Project

Bivvy is a CLI tool that replaces ad-hoc `bin/setup` scripts with a declarative YAML configuration and an interactive CLI. It uses a Template Registry instead of hardcoded language logic, so users can override behavior at every level. It is published on crates.io and supports macOS (arm64, x64), Linux (arm64, x64) and Windows (x64).

- Bivvy is a declarative orchestrator, not a collection of hardcoded scripts.
- It can inject pre-defined YAML templates during `bivvy init`.
- It tracks execution state to enable smart re-runs.

## Rustdoc

Bivvy's public API documentation is rustdoc. Add `///` and `//!` doc comments to public items, and keep doc tests self-contained and runnable:

- Prefer runnable examples with real fixtures built with `tempfile`.
- Use `no_run` only for code that truly can't run in tests, such as interactive terminal input or network calls to real servers.
- Use `ignore` only for pseudocode that won't compile.
- Never use `ignore` or `no_run` because setup is tedious.

Rustdoc is the only exception to the Comments section and to the Documentation section's limit on documenting code.

## User-facing documentation

User-facing documentation lives in `docs/`, as pages served by Starlight on Bivvy's website.

- Write for someone who has never seen the source code.
- Put each page in the `docs/` folder for its topic: `commands`, `configuration`, `guides`, `installation`, `reference` or `templates`.
- When adding a new command, feature, or config option, add or update the corresponding `docs/` page.

## Coding standards

- Use `anyhow::Result` for application errors and `thiserror` for library and domain errors. Error messages must be actionable and give context.
- Support the `--verbose`, `--quiet` and `--non-interactive` flags.
- Mask secrets in all output (`*_KEY`, `*_SECRET`, `*_TOKEN`, and similar).
- Use spinners and progress indicators from `indicatif`.
- Steps must be safe to re-run. Use `check` or `checks` to detect work that is already done, and prompt before re-running completed steps unless `--force` is given.
- Never use deprecated APIs. Check dependency versions.

## Tests

- Write failing tests first. New or updated tests must fail for the right reason before you implement.
- Never skip, disable, or modify tests to make them pass.
- Never move on to other work while tests are failing.
- Use the actual user-facing messages in `expect()` calls, not partial strings.
- Use `Cli::parse_from([...])` in tests and doc examples. Only `main()` calls `Cli::parse()`.

Test layers:

| Layer | Tools | Covers |
|---|---|---|
| Unit | `cargo test` | individual functions, parsing, logic |
| Integration | `assert_cmd`, `tempfile` | CLI commands, file I/O, config loading |
| Snapshot | `insta` | CLI output format, error messages |

Rust CLI testing norms:

- Use `assert_cmd` and `predicates` for integration tests, asserting on stdout, stderr and exit code in one chain.
- Use `tempfile::TempDir` for all filesystem side effects. Never write to the real filesystem or rely on the current directory.
- Use `insta` snapshots for output formats, including `--help` output.
- Test the binary as a subprocess with `Command::cargo_bin`, not by calling internal functions.
- For PTY and interactive tests, use `rexpect` or `expectrl` and always set timeouts.
- Isolate tests from the user's environment: set `HOME` to a temporary folder, clear interfering environment variables, and don't depend on global state.
- For commands with `--json` output, parse the JSON and assert on structure and values.

## System tests

These rules apply to all PTY-based system tests in `tests/system`.

- Never call `.ok()` on an expect or assertion result, and never write `if s.expect(...).is_ok()`. If a prompt is expected, `unwrap()` it. If it is genuinely conditional, assert on the other path too.
- A test that only asserts `expect(Eof)` proves nothing. Assert on specific output before checking EOF.
- Verify exit codes for commands that document them. Bivvy defines exit codes 0, 1, 2 and 130.
- Don't define config constants or fixtures that are never used or only partly exercised.
- Every test makes at least one assertion on specific output content.
- Cover documented behavior: flags, output formats, exit codes, error messages and config options.
- Test error conditions, not only happy paths: invalid configs, missing files, failed commands and malformed input must produce specific, documented errors and exit codes.
- For commands that create files, change state, or produce structured output, read the result back and verify it.
- Exercise real interactive flows: send keystrokes, check prompts and options, and assert on the outcome of every action a prompt triggers.
- For multi-phase commands, such as `init` followed by a run, verify every phase that runs.
- Use real commands such as `git`, `rustc`, `cargo`, `node` or `python` as step commands. Never use `echo`, `ls`, `cat`, `true` or other shell builtins as stand-ins.
- Use configs that exercise the features under test: dependencies, watches, completed checks, templates, environment constraints and multi-step workflows.

## Commit messages

- The subject is in the imperative mood, at most 50 characters, starts with a capital letter, has no period at the end, and has no type prefix such as `feat:`.
- A blank line separates the subject from the body.
- Wrap the body at 72 characters, and explain what and why, not how.

## Scope

- Don't stray from the implementation plan without explicit approval.
- Don't over-engineer or add features that aren't in the plan.
