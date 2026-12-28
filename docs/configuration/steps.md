---
title: Step Configuration
description: Configuring setup steps in Bivvy
---

# Step Configuration

Steps are the building blocks of Bivvy workflows. Each step represents
a task to be executed during setup.

## Basic Step

```yaml
steps:
  install_deps:
    command: npm install
    title: Install dependencies
    description: Install Node.js dependencies from package.json
```

`title` is the short label shown in CLI output and progress
indicators; `description` is a longer human-readable explanation
shown in `bivvy list` and other reflective commands.

## Sensitive Steps

Mark steps that handle sensitive data:

```yaml
steps:
  fetch-secrets:
    command: vault read secret/myapp
    sensitive: true
    description: Fetch secrets from Vault
```

Sensitive steps receive special treatment:

1. **Confirmation prompt**: In interactive mode, Bivvy asks for
   confirmation before running sensitive steps

2. **Hidden in dry-run**: The actual command is not shown during
   `--dry-run`, displaying `[SENSITIVE - command hidden]` instead

3. **Suppressed output**: Command output is not logged to prevent
   accidental exposure of sensitive data

4. **No history**: Sensitive commands are not recorded in execution
   history

## Auto-Run Behavior

By default, steps that need to run start without asking. Bivvy skips a step
when its `satisfied_when` or `check` passes, or when it already passed with the
same [inputs](state.md#recorded-results). Set `prompt_on_rerun: true` to be
asked first when a step passed recently. You can control all of this per step:

```yaml
steps:
  install_deps:
    command: npm install
    auto_run: true           # run without asking (default)
    confirm: false           # always prompt before running (default: false)
    prompt_on_rerun: false   # don't ask before skipping after a recent pass
    rerun_window: "24h"      # run again 24 hours after the last pass
```

Setting `confirm: true` forces the step to always prompt before running,
regardless of `auto_run`. This is useful for destructive or irreversible
operations.

See [Auto-Run and the Decision Engine](../guides/auto-run.md) for the
full explanation of how Bivvy decides whether to run, skip, or prompt for
each step.

## Always Re-run a Step

Set `force: true` to run a step every time, whatever its `check`, `checks`,
`satisfied_when`, and recorded results say:

```yaml
steps:
  migrate:
    command: "bin/rails db:migrate"
    force: true
```

- If the step also sets `confirm: true` or `sensitive: true`, Bivvy still asks before it runs.
- Preconditions and [`requires_passed`](#requiring-passed-steps-across-runs-requires_passed) still apply.
- Removing a step's checks does not make it run every time. Bivvy still skips it when it already passed with the same inputs.

To force a step for one run only, see [Forcing Re-run](completed-checks.md#forcing-re-run).

## Continuing After Failure

Set `allow_failure: true` to let a step fail without aborting the
workflow. The run continues with the next step, and the failure is
reported in the summary.

```yaml
steps:
  optional_lint:
    command: "yarn lint"
    allow_failure: true
```

Use this for non-critical steps where the workflow should still finish
even if the step exits non-zero.

## Retries

Re-attempt a step if its command exits non-zero. `retry` is the number
of additional attempts after the first failure (so `retry: 2` runs the
command up to three times total before reporting failure):

```yaml
steps:
  flaky_test:
    command: "yarn test:e2e"
    retry: 2
```

Bivvy checks [`requires_passed`](#requiring-passed-steps-across-runs-requires_passed) again before each attempt. A failed attempt may have changed a file that a required step depends on. If the required step was skipped earlier in this run, Bivvy runs it once and then tries your step again. Otherwise your step is blocked.

## Run Lock

Set `run_lock: true` on a step so only one locked step can run at a time in this worktree (this copy of your repository), across all runs. While it runs, Bivvy records which run, workflow, and step hold the lock.

```yaml
steps:
  test-suite:
    command: "cargo test"
    run_lock: true
    rerun_window: "0"
```

If another run reaches a locked step while the lock is held, Bivvy does not start the step. It reports the step as blocked and exits with code `6`:

```text
Another run is active in this worktree (step 'test-suite' in workflow 'commit-check', pid 12345). Stop it with 'bivvy cancel' before starting another run.
```

The run that hit the lock starts no further steps. Steps it did not reach are reported as `pending`.

To see whether a locked step is running, use [`bivvy status --active`](../commands/status.md#checking-for-an-active-run). To stop it and every program it started, use [`bivvy cancel`](../commands/cancel.md). Bivvy removes the lock when the step finishes, fails, or is cancelled. A lock left behind by a run that crashed is ignored.

Use `run_lock` for a step that must not run twice at the same time in one folder. Without it, if two runs of the same step overlap, only the run that started last decides whether the step's work here counts as finished.

## Run-Slot Weight

When `settings.run_slots.budget` is configured, set `slot_weight` to declare how many machine-wide slots a step consumes while running.

```yaml
steps:
  full-test-suite:
    command: "cargo test --workspace"
    slot_weight: all
  lint:
    command: "cargo clippy"
    slot_weight: 1
  check-message:
    command: "scripts/check-message.sh"
    slot_weight: 0
```

- Omit `slot_weight` to inherit `settings.defaults.slot_weight` (defaults to `1`).
- Set `slot_weight: all` (or `full`) to claim the entire configured budget.
- Set a positive integer (such as `2` or `4`); values larger than the machine budget clamp to the budget so shared configs still run on smaller machines.
- Set `slot_weight: 0` to let a lightweight step run without taking any slots.
- `weight` is another name for `slot_weight`. You can use either one.

See [Machine-Wide Run Slots and Resource Checks](settings.md#machine-wide-run-slots-and-resource-checks) for configuring the budget, wait limit, disk floor, and load limit.

## Input Files (`input_files`)

Bivvy skips a step that already passed with the same [inputs](state.md#recorded-results). By default, all your project files count as inputs, so any change makes the step run again. Set `input_files` (alias `input_globs`) to count only the files that matter:

```yaml
steps:
  rust-tests:
    command: "cargo test"
    input_files:
      - "src/**"
      - "tests/**"
      - "Cargo.toml"
      - "Cargo.lock"
      - "!src/generated/**"
```

If none of these files changed since the step last passed, Bivvy skips it.

If the step has a `check` that passes or fails, the check decides instead. To make a check notice changed input files, see [Watch all of a step's inputs](completed-checks.md#watch-all-of-a-steps-inputs).

You can also set `input_files` per environment or in workflow `overrides`.

### Write patterns

- Write patterns relative to your project folder (the folder that holds `.bivvy/`).
- A folder name, with or without a trailing `/`, matches every file inside it.
- `*` matches names in one folder. `**` also looks in the folders inside it.
- Start a pattern with `!` to leave files out. Later patterns override earlier ones, so `!` leaves out files matched by the patterns above it.
- A list with only `!` patterns counts every project file except those.

A pattern may match nothing. When a matching file appears, changes, or is deleted, the step runs again. This lets you list files that only some projects have. If a file must exist, use a [`check`](completed-checks.md#presence) or a [precondition](#preconditions).

An empty pattern, or `!` on its own, is an error. Bivvy stops with exit code `2` and names the pattern.

### Count ignored files

Files that `.gitignore` ignores don't count by default. They count when you point at them directly:

| Pattern | Which ignored files count |
|---|---|
| `.env` | That file |
| `dist` | Everything in the folder, if `.gitignore` ignores the folder or new files directly inside it |
| `dist/**` | Everything in the folder, if `.gitignore` ignores the folder itself. Files ignored by a narrower rule, such as `dist/*.js`, don't count. |
| `dist/*.js` | Every match, because the pattern has no `**` |
| `src/**` | None, unless `.gitignore` ignores `src` itself |

- A pattern such as `*` also counts ignored files at that level, such as `.env` or `.DS_Store`.
- Some `.gitignore` files ignore everything and then allow certain files. In such a folder, naming the folder counts its ignored files too. This can cause extra runs, but never a missed change.

### Count a file outside the project

Name the file exactly:

```yaml
steps:
  lint:
    command: "yarn lint"
    input_files:
      - "src/**"
      - "../shared/eslint.config.js"
      - "~/.config/linter.json"
```

Wildcards don't work outside the project folder. Bivvy stops with exit code `2` and asks you to name each file.

If a list names only outside files, no project files count.

## Result Key Inputs (`result_key`)

Set `result_key` to run a step again when something other than a file changes, such as a commit message or the version of a tool. It affects only the step that sets it.

```yaml
steps:
  check-message:
    command: "scripts/check-message.sh"
    input_files:
      - "scripts/check-message.sh"
    result_key:
      env: [COMMIT_MESSAGE]
```

| Field | Default | What it does |
|-------|---------|--------------|
| `env` | `[]` | Environment variables whose values count as inputs. Bivvy never saves the values themselves. |
| `commands` | `[]` | Commands whose output counts as an input. They run in the project folder, with the same environment variables as the step. |
| `files` | `true` | Whether file changes count too. Set it to `false` to leave files out. Bivvy then ignores the step's `input_files`, and `bivvy lint` warns if you set both. |

- If a value or a command's output changes, the step's earlier pass stops counting, both for reuse and for `requires_passed`. If it changes back, the earlier pass counts again.
- If a command fails, Bivvy runs the step and does not save its result, so steps that list it in `requires_passed` stay blocked.
- If a value or a command's output changes while the step is running, Bivvy does not save its pass.
- With `files: false`, set at least one entry in `env` or `commands`. The step's command and settings still count.
- You can also set `result_key` per environment or in workflow `overrides`. An override replaces the step's whole `result_key`.

To give every step the same extra inputs, use [`settings.state.key`](settings.md#state-and-recorded-results) instead.

### Run again after a tool is upgraded

Bivvy does not know the version of the tools in a step's `tools` list. If an upgrade should make the step run again, add the command that prints the version:

```yaml
steps:
  lint:
    command: "cargo clippy"
    tools: [rust]
    result_key:
      commands: ["rustc --version"]
```

If a tool the step lists is not installed, earlier results don't count.

### Keep a review after a rebase

This review counts until the commit message or your branch's own staged changes are different:

```yaml
steps:
  review:
    command: "scripts/review.sh"
    result_key:
      env: [COMMIT_MESSAGE]
      commands: ["git diff --cached --merge-base main"]
      files: false
```

The command prints the difference between your staged files and the point where your branch left `main`. After a rebase that leaves this difference the same, Bivvy reuses the review. Steps that use `input_files` still run again if `main` changed their files.

## Requiring Passed Steps Across Runs (`requires_passed`)

Use `requires_passed` to block a step until other steps have passed on their current [inputs](state.md#recorded-results). It takes a list of step names:

```yaml
steps:
  lint:
    command: "cargo clippy"
    input_files:
      - "src/**"
  review:
    command: "scripts/review.sh"
    input_files:
      - "src/**"
      - "docs/**"
  test:
    command: "cargo test"
    input_files:
      - "src/**"
      - "tests/**"
    requires_passed: [lint, review]
```

This works in every project, with or without git, and with either [`settings.state.mode`](settings.md#state-and-recorded-results).

Nothing bypasses this rule. It also applies with `--only`, `--step`, `--force`, `--force-all`, `force: true`, `--fresh`, and in every workflow. To change what a step needs, change its list. You can set a different list per environment or in workflow `overrides`. An empty list (`requires_passed: []`) removes the rule there.

### What counts as passed

- The required step ran and passed on its current inputs, in this run or an earlier one. With `mode: tree`, a pass from another worktree counts too.
- A passing `check` alone is not enough. If the required step is part of the run and has no pass yet, Bivvy runs it once, even if its `check` passes.
- If the required step's `check` fails, for example because a file it created is gone, the pass does not count.
- A step that Bivvy left alone because of [`prompt_on_rerun`](../guides/auto-run.md#prompt_on_rerun) and whose inputs changed has not passed.

Bivvy checks this when the step's turn comes and again right before each attempt, including retries and after waiting for a run slot. If a required step's pass no longer counts, Bivvy runs that step once if it was skipped earlier in this run. Otherwise your step is blocked.

### When a step is blocked

Bivvy names each step that has not passed, says why, and shows the command to run:

```text
Blocked (required step 'lint' has no valid pass: no recorded result for the current inputs; run it with: bivvy run --only lint)
```

Run the command it shows, then run your step again.

The message changes with the cause:

| Message | What it means |
|---|---|
| `has no valid pass: no recorded result for the current inputs` | The step has not run with these inputs |
| `has no valid pass: inputs changed since the last run in this folder` | The step has not run since its inputs changed |
| `has no valid pass: inputs changed during the last run in this folder: src/lib.rs` | The step changed its own input files. Run it again. |
| `has no valid pass: failed 5 minutes ago with the same inputs` | The step failed the last time it ran on these inputs |
| `failed in this run and has to be fixed first` | Fix the failure, then run both steps |
| `passed in this run, but its input files changed afterwards: src/lib.rs` | A later step or an edit changed the files. Bivvy does not run the step a second time in the same run. |
| `ran, but its input files changed while it ran: src/lib.rs` | The step changed its own input files. Run it again. |
| `asks for 'region', which has no default answer` | Run both steps together, so you can answer the question |

The run exits with code `6`. If a step also failed, it exits with code `1` instead. With `--json`, the blocked step has `block_reason: "required_steps_not_passed"`. A `--dry-run` reports the block too.

### Fix a config error

Bivvy stops with exit code `2` before it runs anything when a list names a step that does not exist, a step requires itself, or steps require each other in a circle.

Earlier versions also accepted an object with `steps` and `hard`. Bivvy now stops and shows the list to write:

```text
Step 'test': requires_passed takes a list of step names. Write it as requires_passed: [lint, review]
```

Replace this:

```yaml
requires_passed:
  steps: [lint, review]
  hard: false
```

With this:

```yaml
requires_passed: [lint, review]
```

The list always blocks. If you used `hard: false` to get past the rule in some cases, set a shorter list in that workflow's `overrides` or for that environment.

## Reusing Recorded Results (`reuse_recorded_result`)

Bivvy skips a step that already passed with the same [inputs](state.md#recorded-results). You don't need to turn this on. To turn it off for a step, set `reuse_recorded_result: false`:

```yaml
steps:
  smoke-test:
    command: "scripts/smoke-test.sh"
    reuse_recorded_result: false
```

The step then runs each time, unless its `check` or `satisfied_when` passes. Bivvy still records its result, so it counts for `requires_passed`.

- You can also set it per environment, in workflow `overrides`, or for all steps under `settings.defaults`.
- `reuse_recorded_result: true` is the default and changes nothing, unless it overrides a broader `false`.
- To ignore recorded results for one run, use [`bivvy run --fresh`](../commands/run.md).
- To run a step every time, whatever its checks say, use [`force: true`](#always-re-run-a-step).

## Timeouts and No-Output Watchdog

Set `timeout` to stop a step if it runs longer than a fixed wall-clock limit, and set `no_output_timeout` to stop a step if it produces no stdout or stderr output for a set duration.

```yaml
steps:
  test-suite:
    command: "cargo test"
    timeout: "30m"
    no_output_timeout: "5m"
```

Both fields accept whole seconds (such as `600`) or duration strings with a unit suffix (`"500ms"`, `"30s"`, `"5m"`, `"1h"`, `"1d"`). Set either field to `0`, `"0"`, `"none"`, or `"off"` to disable a default inherited from `settings.defaults`.

The `timeout` limit covers the step's `before` commands, its command, and its `after` commands together. Each retry gets the full limit again.

When either limit runs out, Bivvy stops the step and every process it started, and marks the step as failed. The error reads `Command timed out after 30m` or `Command stopped after 5m with no output`. You can see it in the run output, in `bivvy last`, and in the `error` field of `bivvy status --json`.

## Elevated Permissions

Mark steps that require sudo so Bivvy can warn ahead of time and avoid
mid-run password prompts in unexpected places.

```yaml
steps:
  install_system_pkg:
    command: "sudo apt-get install -y postgresql-client"
    requires_sudo: true
```

## Completed Checks

Determine if a step is already complete:

```yaml
steps:
  node_modules:
    command: npm install
    check:
      type: presence
      target: node_modules
      kind: file

  bundle:
    command: bundle install
    check:
      type: execution
      command: bundle check
      validation: success
```

### Check Types

- `presence`: Check if a file, directory, or binary exists
- `execution`: Check if a command exits with code 0
- `change`: Check if a file, or anything the step uses, has changed since the step last succeeded
- `all`: All sub-checks must pass
- `any`: At least one sub-check must pass

## Satisfaction Conditions

Use `satisfied_when` to declare when a step's purpose is already fulfilled,
based on multiple conditions or checks from other steps. All conditions
must pass for the step to be skipped.

```yaml
steps:
  build:
    command: "yarn build"
    depends_on: [install_deps]
    satisfied_when:
      - ref: install_deps.deps_present
      - type: presence
        target: "dist"
        kind: file
      - type: change
        target: "."
```

When a step has `satisfied_when` conditions, they decide alone. If they
don't all pass, the step runs, even if its `check` would have passed. See [Checks](completed-checks.md#satisfied_when) for the full
syntax and evaluation rules.

## Preconditions

A precondition is a gate that must pass before a step runs. If the
precondition does not pass, the step is blocked and does not run. The run exits
with code `6`, or `1` if another step failed.

```yaml
steps:
  release:
    command: "git tag v1.0.0 && git push --tags"
    precondition:
      type: execution
      command: "test $(git branch --show-current) = main"
      validation: success
```

Preconditions use the same check types as `check`
(`execution`, `presence`, `all`, `any`, etc.) but with
opposite semantics:

| | `check` | `precondition` |
|---|---|---|
| **When check passes** | Step is skipped (already done) | Step proceeds normally |
| **When check fails** | Step runs | Step is blocked |
| **`--force` / `--force-all` behavior** | Bypasses the check | No effect (never bypassed) |

To switch off the precondition of a template, see
[Switch off a precondition](../templates/index.md#switch-off-a-precondition).

### Combining with Completed Checks

When a step has both `check` and `precondition`, the precondition is
evaluated first. It is a gate on whether running the step is safe at all,
not on whether the step still has work to do, so it runs before Bivvy asks
whether the work is already done. If the precondition fails, the step is
blocked - even if its completed check passes, and even if the step was
forced with `--force` or `--force-all`. Only once the precondition passes
does Bivvy use `satisfied_when`, `check`/`checks`, and recorded results to
decide whether to run or skip.

```yaml
steps:
  release:
    command: "git tag v1.0.0 && git push --tags"
    check:
      type: execution
      command: "git tag -l v1.0.0 | grep -q v1.0.0"
      validation: success
    precondition:
      type: all
      checks:
        - type: execution
          command: "test $(git branch --show-current) = main"
          validation: success
        - type: execution
          command: "git diff --quiet"
          validation: success
```

## Dependencies

Specify step dependencies:

```yaml
steps:
  database:
    command: rails db:setup
    depends_on: [deps, migrations]
```

## Environment Variables

Set step-specific environment variables:

```yaml
steps:
  test:
    command: npm test
    env:
      NODE_ENV: test
      CI: "true"
    env_file: .env.test
    env_file_optional: false   # default: fail if env_file is missing
```

Set `env_file_optional: true` to silently skip a missing env file
instead of failing - useful when the file may exist on developer
machines but not in CI:

```yaml
steps:
  dev_only:
    command: bin/dev
    env_file: .env.local
    env_file_optional: true
```

### Required Environment Variables

`required_env` lists environment variable names that must be present
(non-empty) when the step runs. If any are missing, the step fails
before its `command` executes:

```yaml
steps:
  deploy:
    command: bin/deploy
    required_env:
      - DEPLOY_KEY
      - TARGET_HOST
```

### Environment Variable Precedence

Bivvy layers env vars from broadest scope to narrowest, then lets the
shell win on top. Lowest priority first:

1. `settings.env_file` - global file declared in
   [project settings](settings.md#global-environment-variables)
2. `settings.env` - global inline values
3. `workflow.env_file` - file declared on the workflow that lists the step
4. `workflow.env` - inline values declared on the workflow that lists the step
5. `step.env_file` - file declared on the step
6. `step.env` - inline values on the step (per-environment overrides
   are merged into this layer; see
   [Per-Environment Overrides](#per-environment-overrides))
7. `workflow.overrides.<step>.env` - values a workflow sets for this step
8. **Parent process environment** - variables exported in your shell

The parent process env wins last, so
`DATABASE_URL=postgres://override bivvy run` will override any
`DATABASE_URL` declared in YAML. This matches how Make, npm scripts,
and `docker run -e` handle command-line env overrides.

## Hooks

Run commands before and after the step:

```yaml
steps:
  database:
    command: rails db:setup
    before:
      - echo "Starting database setup..."
    after:
      - echo "Database ready!"
```

By default, `after` commands run only when the step succeeds.

### Run After Commands on Any Outcome

Set `after_always: true` to run a step's `after` commands whether the step passes, fails, stops in a `before` hook, or is interrupted with Ctrl-C or [`bivvy cancel`](../commands/cancel.md):

```yaml
steps:
  test-suite:
    command: cargo test
    after:
      - rm -rf tmp/test-logs
    after_always: true
```

You can also set `after_always` as a global default under `settings.defaults.after_always`, as a default for the steps a workflow lists under `workflows.<name>.settings.after_always`, or per step inside `workflows.<name>.overrides.<step>.after_always`.

Every `after` command receives the step outcome in environment variables, whether or not `after_always` is set:

| Variable | Value |
|----------|-------|
| `BIVVY_STEP_OUTCOME` | `passed`, `failed`, or `cancelled` |
| `BIVVY_STEP_NAME` | Name of the step |
| `BIVVY_STEP_EXIT_CODE` | Step command exit code when available. Unset if a `before` command failed, the step timed out, the command could not start, or the step was interrupted. |

When `after_always: true` is enabled, a failing `after` command is reported in stderr and logs without changing the step's own result or hiding the step's own error, and any remaining `after` commands still run.

When a step passes with `after_always: true`, its `after` commands share the time left in the step's `timeout` and are covered by `no_output_timeout`; if a limit is hit, the command is stopped and reported as an `after` command error without changing the step result. When a step fails or is cancelled, `after` commands still run even if the step's `timeout` already expired, while `no_output_timeout` still stops hung teardown commands.

In a [parallel run](settings.md#parallel-execution), a step with `after_always: true` and `after` commands does not run at the same time as another such step or a `run_lock` step.

## Requirements

Declare system-level prerequisites that must be available before a
step runs. The canonical field name is `tools`; the old name
`requires` is accepted as an alias for backward compatibility.

```yaml
steps:
  bundle_install:
    command: bundle install
    tools:
      - ruby
      - postgres-server
```

If the step has to run and a requirement is missing, Bivvy offers to install it.
Without it, the step and the steps that depend on it are blocked. See [Requirements](requirements.md) for the full list of
built-in requirement names and custom requirement definitions.

## Environment Filtering

Restrict a step to specific environments with `only_environments`:

```yaml
steps:
  seed_data:
    command: rails db:seed
    only_environments:
      - development
      - staging
```

Steps with an empty list (the default) run in all environments.

## Per-Environment Overrides

Override step fields for specific environments:

```yaml
steps:
  database_setup:
    command: rails db:setup
    env:
      RAILS_ENV: development

    environments:
      ci:
        command: rails db:schema:load
        env:
          RAILS_ENV: test
      docker:
        env:
          DATABASE_HOST: db
          RAILS_ENV: null  # Removes RAILS_ENV in Docker
```

Only the fields you specify are overridden; everything else inherits from
the base step. Set an env var to `null` to remove it for that environment.

See [Environments](environments.md) for all overridable fields and
detection configuration.
