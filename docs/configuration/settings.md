# Settings

Global settings control Bivvy's behavior across all workflows.

## Basic Settings

```yaml
settings:
  defaults:
    output: verbose        # verbose | quiet | silent
  logging: true            # Enable JSONL event logging (default: true)
  log_retention_days: 30   # Max age of log files in days (default: 30)
  log_retention_mb: 500    # Max total size of log files in MB (default: 500)
```

See [Event log](../guides/event-log.md) for the file location, retention
settings, and event format.

## Output Modes

| Mode | Description |
|------|-------------|
| `verbose` | Show all output (default) |
| `quiet` | Show only step names and errors |
| `silent` | Show only errors (set via the `output: silent` config; no equivalent CLI flag) |

Override per-run:

```bash
bivvy --verbose
```

```bash
bivvy --quiet
```

The `--verbose` flag also shows why each step runs. The `output: verbose` setting does
not.

The CLI exposes `--verbose` and `--quiet`. There is no `--silent`
flag - the `silent` output mode can only be set in YAML.

## Global Environment Variables

Set environment variables for all steps:

```yaml
settings:
  env:
    RAILS_ENV: development
    DEBUG: "true"
```

Or load from a file:

```yaml
settings:
  env_file: .env.bivvy
```

Both forms can be combined; values in `env:` win over `env_file`. These
project-wide values are the lowest layer in the env stack - workflow
and step values override them, and shell-exported variables override
everything. See
[Environment Variable Precedence](steps.md#environment-variable-precedence).

### Custom Secret Patterns

Add extra environment variable names to be masked in all output:

```yaml
settings:
  secret_env:
    - MY_CUSTOM_SECRET
    - VENDOR_CREDENTIALS
```

Entries are matched **exactly** (no wildcards or globbing). For
pattern-style matching see the built-in patterns documented in
[Secret Masking](secrets.md).

## Parallel Execution

Turn on parallel runs to start steps that don't depend on each other at the same time.

```yaml
settings:
  parallel: true      # Enable parallel execution
  max_parallel: 4     # Maximum concurrent steps (default: 4)
```

When `parallel: true`, Bivvy starts each step as soon as every step it
waits on has finished. A step waits on the steps in its
[`depends_on`](steps.md#dependencies) and
[`requires_passed`](steps.md#requiring-passed-steps-across-runs-requires_passed)
lists. At most `max_parallel` steps run at once. Values below `1` are
treated as `1`.

- A failed step or failed precondition blocks only steps that depend on
  it. Independent steps still run and record their results.
- Completed checks, skips, `--only`, `--skip`, `--force`, state
  recording, and change-check baselines work the same as in sequential
  runs.
- In non-interactive verbose mode, each output line starts with its
  step name (such as `[lint] ...`). In a terminal, each live status
  line shows its step name. The final summary lists every step's result.
- Only one step at a time can run with
  [`run_lock: true`](steps.md#run-lock), or with `after_always: true`
  and `after` commands. Other steps keep running beside it.
- A step that asks a question waits until no other steps are running.
  While a failure menu is open, Bivvy starts no new steps.

## Machine-Wide Run Slots and Resource Checks

Limit how much heavy work runs at the same time across all repositories on a machine, and block or delay steps when free disk space is low or system load is high. Put this section in `~/.bivvy/config.yml` to share one budget across every project, or set it in a project config.

```yaml
settings:
  run_slots:
    budget: 4
    wait_timeout: "5m"
    disk:
      min_free: "10GiB"
      path: "."
      action: refuse
    load:
      max: 8.0
      action: delay
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `budget` | int | disabled | Total slot units shared across all `bivvy` processes on the machine. Must be at least `1` when set. |
| `wait_timeout` | int \| string | unlimited | Maximum wait time for slots or delayed checks (seconds or `"500ms"`, `"30s"`, `"5m"`, `"1h"`). Set `0` or `"0s"` to fail immediately without waiting, or `"none"` to wait until ready. |
| `disk.min_free` | int \| string | - | Minimum free disk space required before a step starts (bytes or `"500MiB"`, `"10GiB"`, `"10GB"`). |
| `disk.path` | path | project root | Path whose filesystem is checked. Relative paths resolve from the project root. |
| `disk.action` | `refuse` \| `delay` | `refuse` | `refuse` blocks the step right away; `delay` (alias `wait`) waits until free space recovers or `wait_timeout` expires. |
| `load.max` | number | - | Maximum allowed 1-minute system load average before a step starts (must be positive). Checked on macOS and Linux; on Windows, Bivvy logs a warning and skips the load check. |
| `load.action` | `refuse` \| `delay` | `refuse` | `refuse` blocks the step right away; `delay` (alias `wait`) waits until load drops or `wait_timeout` expires. |

Each step uses `1` slot by default when `budget` is set. Set `slot_weight` on individual steps (or `settings.defaults.slot_weight`) to assign a custom weight, `0` to skip slot accounting, or `all` to claim the full budget.

While a step waits for slots or a delayed check, Bivvy prints what it is waiting for. If a check refuses or `wait_timeout` expires, Bivvy blocks the step and [exits with code `6`](../commands/run.md#exit-codes) (and reports `block_reason: "slot_unavailable"` under `--json`).

Bivvy checks slots, disk space, and load just before each step runs. Skipped steps never wait. You can set `disk` or `load` without `budget`.

All projects on the machine share the same slots. Set `run_slots` once in `~/.bivvy/config.yml` so every project uses the same budget.

## State and Recorded Results

Choose where Bivvy keeps step results, and what makes an earlier result stop counting for every step. See [Recorded Results](state.md#recorded-results) for how Bivvy uses them.

```yaml
settings:
  state:
    mode: tree
    max_entries: 500
    key:
      platform: true
      settings: true
      environment: false
      workflow: false
      env:
        - RUSTFLAGS
      commands:
        - "rustc --version"
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `mode` | `folder` \| `tree` | `folder` | `folder` keeps results for each project folder. `tree` (alias `shared`) shares them between all [worktrees](state.md#share-results-between-worktrees) of a git repository. |
| `max_entries` | int | `500` | Most recorded results kept for each step. The least recently used are removed first. Minimum `1`. |
| `key.platform` | bool | `true` | Count the operating system and processor type. |
| `key.settings` | bool | `true` | Count the step's command, hooks, environment variables set in YAML or an `env_file`, `requires_sudo`, and `input_files` patterns. |
| `key.environment` | bool | `false` | Count the active Bivvy environment name. |
| `key.workflow` | bool | `false` | Count the workflow name. |
| `key.env` | list of strings | `[]` | Environment variables whose values count. Bivvy never saves the values themselves. |
| `key.commands` | list of strings | `[]` | Commands whose output counts (for example `rustc --version`). They run in the project folder. If one fails, every step without a passing `check` runs, and its result does not count for `requires_passed`. |
| `baseline_branch` | string | `"main"` | No longer has any effect. You can remove it. |

The `key` settings and `max_entries` work in both modes. To add inputs for one step only, use [`result_key`](steps.md#result-key-inputs-result_key).

Set `settings.defaults.reuse_recorded_result: false` to make every step without a passing `check` run each time, while still recording results for `requires_passed`.

## History Retention

```yaml
settings:
  history_retention: 50  # Keep last 50 runs (default)
```

## Default Rerun Window

By default, a recorded pass does not expire. Set `default_rerun_window` to run
every step again when its last pass is older than this:

```yaml
settings:
  default_rerun_window: "7d"
```

Steps and workflow overrides can set their own [`rerun_window`](../guides/auto-run.md#rerun_window).

| Value | Meaning |
|---|---|
| Not set | A pass does not expire |
| `"30m"`, `"4h"`, `"7d"` | Run again when the last pass is older than this |
| `"0"` or `"never"` | An earlier pass is never enough. Steps run each time unless their own checks pass. |
| `"forever"` | A pass does not expire |

- A step always runs when its inputs changed, even inside the window. The one exception is a step with [`prompt_on_rerun`](../guides/auto-run.md#prompt_on_rerun) in a run where nobody can be asked. This does not apply with `settings.state.mode: tree`.
- A step whose `check` or `satisfied_when` passes is skipped, even after the window.

## Diagnostic Funnel

Control the step failure recovery pipeline:

```yaml
settings:
  diagnostic_funnel: true  # Use diagnostic funnel for failure recovery (default: true)
```

When enabled, step failures are analyzed by a multi-stage pipeline that
produces ranked resolution candidates. When disabled, the legacy pattern
registry is used (single fix per error).

## Default Environment

Set the environment used when `--env` is not provided and no environment
is auto-detected:

```yaml
settings:
  default_environment: staging
```

If omitted, Bivvy falls back to auto-detection and then to `development`.

## Environments

Define custom environments with detection rules, default workflows, and
provided requirements:

```yaml
settings:
  environments:
    staging:
      detect:
        - env: DEPLOY_ENV
          value: staging
      default_workflow: staging
      provided_requirements:
        - postgres-server
        - redis-server

    review_app:
      detect:
        - env: REVIEW_APP
      provided_requirements:
        - docker
```

| Field | Type | Description |
|-------|------|-------------|
| `detect` | list | Environment variable rules for auto-detection |
| `default_workflow` | string | Workflow to use when this environment is active |
| `provided_requirements` | list | Requirements assumed satisfied (skip gap checks) |

Each detect rule checks a single env var. Omit `value` to match on
presence alone.

See [Environments](environments.md) for the full guide.

## Step Defaults

Set default behavior for all steps:

```yaml
settings:
  defaults:
    auto_run: true          # Auto-run unsatisfied steps (default: true)
    prompt_on_rerun: false  # Ask before skipping a step that passed recently (default: false)
    rerun_window: "7d"      # Run steps again after this long (default: a pass does not expire)
    timeout: "30m"          # Default wall-clock step timeout (optional)
    no_output_timeout: "5m" # Default no-output watchdog limit (optional)
    after_always: false     # Run after hooks on failure, before-hook failure, and cancellation (default: false)
    slot_weight: 1          # Default machine-wide run-slot weight (default: 1)
```

Steps can override `timeout` and `no_output_timeout` individually, or set them to `0` or `"none"` to opt out of the project default. See [Timeouts and No-Output Watchdog](steps.md#timeouts-and-no-output-watchdog).

See [Auto-Run and the Decision Engine](../guides/auto-run.md) for details
on how these settings interact.

## Auto-Update

Bivvy checks for new versions in the background after each run and
installs updates automatically. This is enabled by default.

```yaml
settings:
  auto_update: true  # Enable automatic background updates (default)
```

To disable:

```yaml
settings:
  auto_update: false
```

This setting is typically placed in the system config (`~/.bivvy/config.yml`)
since it applies to bivvy itself, not to a specific project. You can also
toggle it from the command line:

```bash
bivvy update --disable-auto-update
bivvy update --enable-auto-update
```

When disabled, you can still update manually with `bivvy update`.

See [`bivvy update`](../commands/update.md) for details on how background
updates work.
