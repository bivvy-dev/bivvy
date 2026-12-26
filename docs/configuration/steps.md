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

By default, steps that need to run execute automatically, and steps that
are already satisfied (via `satisfied_when`, `check`/`checks`, or a recent
successful run) are skipped silently. Set `prompt_on_rerun: true` to be
asked before re-running a step that was satisfied only because it ran
recently. You can control all of this per-step:

```yaml
steps:
  install_deps:
    command: npm install
    auto_run: true           # run without asking (default)
    confirm: false           # always prompt before running (default: false)
    prompt_on_rerun: false   # skip silently after a recent run
    rerun_window: "24h"      # trust a successful run for 24 hours
```

Setting `confirm: true` forces the step to always prompt before running,
regardless of `auto_run`. This is useful for destructive or irreversible
operations.

See [Auto-Run and the Decision Engine](../guides/auto-run.md) for the
full explanation of how Bivvy decides whether to run, skip, or prompt for
each step.

## Always Re-run a Step

Mark a step `force: true` to always re-run it, bypassing its `check`,
`checks`, and `satisfied_when` evaluation. Equivalent to listing the
step in `--force` on every run:

```yaml
steps:
  migrate:
    command: "bin/rails db:migrate"
    force: true
```

Preconditions still apply — they are never bypassed by force. See
[Forcing Re-run](completed-checks.md#forcing-re-run) for the related
CLI flags.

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

When `settings.state.mode` is `tree`, set `input_files` (alias `input_globs`) to declare which files affect a step's result.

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

- If none of the files that match `input_files` changed since the step's shared baseline, Bivvy counts the step as passed without running it.
- Write patterns relative to your project folder (the folder that holds `.bivvy/`).
- A folder name, with or without a trailing `/`, matches every file inside it.
- Prefix a pattern with `!` to exclude matching paths. Later patterns override earlier ones, so `!` excludes files matched by the patterns above it.
- A list with only `!` patterns matches every file except the excluded ones.
- Files ignored by `.gitignore` never count. A `.env` file is usually ignored, so list the variables it sets under the step's [`result_key.env`](#result-key-inputs-result_key) instead.
- Omit `input_files` to treat any changed file relative to the baseline as requiring a run.
- You can also override `input_files` per environment or in workflow `overrides`.

See [Shared Baselines and Worktree Diffs](state.md#shared-baselines-and-worktree-diffs-mode-tree) for how baselines work.

## Result Key Inputs (`result_key`)

When `settings.state.mode` is `tree`, set `result_key` to run a step again when something other than a file changes, such as a commit message. It affects only the step that sets it.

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
| `files` | `true` | Whether file changes count too. Set it to `false` to use only `env` and `commands`. Bivvy then ignores the step's `input_files`. |

- If a value or a command's output changes, the step's earlier pass stops counting, both for reuse and for `requires_passed`. If it changes back, the earlier pass counts again.
- If a command fails, Bivvy runs the step and does not save its result, so steps that list it in `requires_passed` stay blocked.
- If a value or a command's output changes while the step is running, Bivvy does not save its pass.
- With `files: false`, set at least one entry in `env` or `commands`.
- You can also set `result_key` per environment or in workflow `overrides`. An override replaces the step's whole `result_key`.

To give every step the same extra inputs, use [`settings.state.key`](settings.md#tree-keyed-state-and-shared-baselines) instead.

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

Use `requires_passed` with `settings.state.mode: tree` to block a step until named steps have passed on their current inputs. Bivvy checks this rule on every run, including `bivvy run --only <step>`.

```yaml
settings:
  state:
    mode: tree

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

If any required step has not passed on its current inputs, Bivvy refuses to run the gated step, names every missing step, and exits with code `6` (and `block_reason: "required_steps_not_passed"` under `--json`).

By default, `requires_passed` is a hard gate: `--force`, `--force-all`, step `force: true`, and skip prompts cannot bypass it. To let `--force`, `--force-all`, step `force: true`, or a workflow `force` entry bypass a gate, use the object form with `hard: false`:

```yaml
steps:
  test:
    command: "cargo test"
    requires_passed:
      steps: [lint, review]
      hard: false
```

- `requires_passed` only works when `settings.state.mode` is `tree` and the project is in a git repository. Otherwise Bivvy blocks the step on every run and exits with code `6`.
- A required step's earlier pass stops counting when you change a file that matches that step's `input_files`. If the required step has no `input_files`, changing any file makes it run again.
- A required step counts only after it has actually run and passed on the current files. If its `check` passed and Bivvy skipped it, it does not count. Run it once with `--force` to record a pass.
- If a required step's `input_files` change while it is running, Bivvy does not save its pass.
- In a full workflow run, Bivvy runs any in-workflow `requires_passed` prerequisites before the gated step.
- You can override `requires_passed` per environment or in workflow `overrides`.

See [Shared Baselines and Worktree Diffs](state.md#shared-baselines-and-worktree-diffs-mode-tree) for how recorded results work.

## Reusing Recorded Results (`reuse_recorded_result`)

When `settings.state.mode` is `tree`, steps return their recorded pass without running again whenever their inputs already passed. Control this behavior per step, per environment, per workflow override, or globally under `settings.defaults.reuse_recorded_result`:

```yaml
settings:
  state:
    mode: tree
  defaults:
    reuse_recorded_result: false

steps:
  lint:
    command: "cargo clippy"
    input_files: ["src/**"]
  test:
    command: "cargo test"
    input_files: ["src/**", "tests/**"]
    requires_passed: [lint]
    reuse_recorded_result: true
```

- Set `reuse_recorded_result: true` to return the recorded pass without running when inputs are unchanged.
- Set `reuse_recorded_result: false` to always run the step while still recording its pass or failure for downstream `requires_passed` gates.
- Omit `reuse_recorded_result` to keep the default (`true` in `tree` mode, `false` in `folder` mode).

See [Shared Baselines and Worktree Diffs](state.md#shared-baselines-and-worktree-diffs-mode-tree) for how recorded results work.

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
- `change`: Detect if a target has changed from baseline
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
```

When `satisfied_when` is present, it takes priority over `check` -- if
the conditions fail, the step runs even if `check` alone would have
passed. See [Checks](completed-checks.md#satisfied_when) for the full
syntax and evaluation rules.

## Preconditions

A precondition is a gate that must pass before a step runs. If the
precondition fails, the step fails immediately with a hard error.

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
| **When check fails** | Step runs | Step fails (hard stop) |
| **`--force` / `--force-all` behavior** | Bypasses the check | No effect (never bypassed) |

### Combining with Completed Checks

When a step has both `check` and `precondition`, the precondition is
evaluated first. It is a gate on whether running the step is safe at all,
not on whether the step still has work to do, so it runs before Bivvy asks
whether the work is already done. If the precondition fails, the step is
blocked - even if its completed check passes, and even if the step was
forced with `--force` or `--force-all`. Only once the precondition passes
does Bivvy evaluate `satisfied_when`, then `check`/`checks`, then execution
history to decide whether to run or skip.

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
instead of failing — useful when the file may exist on developer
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

1. `settings.env_file` — global file declared in
   [project settings](settings.md#global-environment-variables)
2. `settings.env` — global inline values
3. `workflow.env_file` — file declared on the active workflow
4. `workflow.env` — inline values declared on the active workflow
5. `step.env_file` — file declared on the step
6. `step.env` — inline values on the step (per-environment overrides
   are merged into this layer; see
   [Per-Environment Overrides](#per-environment-overrides))
7. **Parent process environment** — variables exported in your shell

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

You can also set `after_always` as a global default under `settings.defaults.after_always`, as a workflow default under `workflows.<name>.settings.after_always`, or per step inside `workflows.<name>.overrides.<step>.after_always`.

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

When a requirement is missing, Bivvy offers to install it before running
the step. See [Requirements](requirements.md) for the full list of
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
