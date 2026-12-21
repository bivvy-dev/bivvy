---
title: bivvy run
description: Run setup workflow
---

# bivvy run

The main command to run your setup workflow.

## Usage

```bash
bivvy
```

```bash
bivvy run
```

Run a named workflow:

```bash
bivvy run -w ci
```

Run a single step directly without a workflow:

```bash
bivvy run --step install_deps
```

Run multiple steps directly without a workflow:

```bash
bivvy run -s install_deps,migrate_db
```

## Options

| Option | Short | Description |
|--------|-------|-------------|
| `--workflow` | `-w` | Workflow to run (default: "default"). Cannot be used with `--step` |
| `--step` | `-s` | Run specific steps without a workflow (comma-separated). Cannot be used with `--workflow` |
| `--only` | | Run only specified steps (comma-separated) |
| `--skip` | | Skip specified steps (comma-separated) |
| `--skip-behavior` | | How to handle skipped dependencies |
| `--force` | `-f` | Force re-run of specified steps (comma-separated), bypassing `satisfied_when`, `check`/`checks`, the rerun window, and recorded results (in tree mode) |
| `--force-all` | | Force re-run of every step, bypassing `satisfied_when`, `check`/`checks`, the rerun window, recorded results (in tree mode), and step-level behavior configuration. Preconditions are still enforced |
| `--fresh` | | Discard all saved satisfaction records and evaluate every step again. In tree mode, also ignores recorded results; steps run again and record new results |
| `--resume` | | Resume interrupted run |
| `--save-preferences` | | Save prompt answers |
| `--dry-run` | | Preview without executing |
| `--env` | `-e` | Set active environment (e.g., `ci`, `staging`) |
| `--diagnostic-funnel` | | Force diagnostic analysis on (overrides config) |
| `--no-diagnostic-funnel` | | Disable diagnostic analysis, use legacy pattern matching |
| `--non-interactive` | | Use defaults, never show prompts |
| `--json` | | Output a single JSON report on stdout, never show prompts |
| `--trust` | | Approve new remote config, script, and template source URLs without asking, and remember them. See [Approve remote URLs](../configuration/index.md#approve-remote-urls) |
| `--ci` | | Deprecated: use `--non-interactive` and `--env ci` instead |

## Skip Behaviors

When using `--skip`, you can control how dependents are handled:

- `skip_with_dependents` (default): Skip the step and all its dependents
- `skip_only`: Skip only this step, attempt to run dependents
- `run_anyway`: Don't actually skip, run the step anyway

## Examples

Run a single step without using any workflow:

```bash
bivvy run --step install_deps
```

Run multiple steps without using any workflow:

```bash
bivvy run -s install_deps,migrate_db
```

`--step` replaces `-w`/`--workflow` for that run, so the two flags cannot be combined. Unlike `--only`, which filters the steps of a workflow, `--step` runs steps straight from your project config without loading a workflow. If any step name passed to `--step` is not configured, Bivvy exits with code `2` and names the unknown step along with available steps.

Run only database setup from the selected workflow:

```bash
bivvy run --only=database
```

If any step passed to `--only` is not part of the selected workflow, Bivvy exits with code `2` and names the workflow that contains the step when one exists.

Skip seeds step:

```bash
bivvy run --skip=seeds
```

Force re-run of node_deps:

```bash
bivvy run --force=node_deps
```

Force re-run of every step in the workflow, bypassing completed checks,
`satisfied_when`, the rerun window, and step-level behavior configuration
(preconditions are still enforced):

```bash
bivvy run --force-all
```

Discard saved satisfaction records and evaluate every step again. Unlike
`--force-all`, this still uses each step's checks. It only ignores earlier
"satisfied" records:

```bash
bivvy run --fresh
```

With `settings.state.mode: tree`, `--fresh` also ignores recorded results, so every step without a passing `check` runs again and records its new result. `requires_passed` still applies.

Preview what would run:

```bash
bivvy run --dry-run
```

Run with a specific environment:

```bash
bivvy run --env staging
```

Run without interactive prompts:

```bash
bivvy run --non-interactive
```

Run and print a machine-readable JSON report:

```bash
bivvy run --json
```

Run with a specific workflow:

```bash
bivvy run --workflow=production
```

## Progress Display

While a workflow runs, Bivvy pins a progress bar at the bottom of the
terminal showing overall workflow progress (`X/Y steps`) and elapsed
time. Step output and status messages scroll above it, so the bar
stays visible without disrupting log output.

The pinned bar is suppressed when:

- The terminal can't render progress (e.g. `TERM=dumb`, `NO_COLOR`, or non-TTY stderr)
- The run is non-interactive (`--non-interactive`, `--ci`) or auto-detected CI. See [CI Integration](/guides/ci-integration/)
- Output mode is `silent`

## Configuration Loading

`bivvy run` performs a two-phase load. Phase 1 reads only `.bivvy/config.yml` to resolve the workflow name (honoring the active environment's `default_workflow`). Phase 2 then walks the full resolution chain (`extends:` → `~/.bivvy/config.yml` → `.bivvy/config.yml` → `.bivvy/steps/*.yml` → the named `.bivvy/workflows/<name>.yml` → `.bivvy/config.local.yml`) with only the requested workflow file in the chain. Sibling workflow files are not parsed, so a malformed neighbor cannot break a run of an unrelated workflow. See [Portable Workflow Files](../configuration/workflows.md#portable-workflow-files) for the full resolution order.

When you pass `--step` / `-s`, Bivvy skips workflow loading completely. It reads your project config, `.bivvy/steps/*.yml`, and `.bivvy/config.local.yml` without parsing `.bivvy/workflows/*.yml`, so no workflow is required and workflow-level settings or overrides are not applied.

Before it downloads anything, `bivvy run` checks script keys and URLs, `extends:` URLs, and `auth:` settings. If one is invalid, the run stops with `Invalid configuration: <problem>` and exit code `2`. Bivvy checks again after it loads remote configs, so a bad setting in a downloaded config stops the run before any script or template source is downloaded. See [Lint Rules](../reference/lint-rules.md#invalid-script).

If a URL leads to an address Bivvy refuses, such as a cloud metadata address, the run stops with exit code `2` before anything is sent there. See [Addresses Bivvy refuses](../configuration/index.md#addresses-bivvy-refuses).

## Configuration Warnings

If a config file has an unrecognized field under `settings:` or inside a step
(for example the typo `paralel:` instead of `parallel:`, or a removed field),
`bivvy run` prints a warning that names the field and then continues. The
unknown field is ignored, so the rest of the configuration still loads, but the
setting you intended has no effect until the spelling is fixed. Run
[`bivvy lint`](lint.md) to catch these before a run.

## Failure Recovery

When a step fails, Bivvy analyzes the error output and presents an interactive
recovery menu with fix suggestions, retry, skip, shell, and abort options. See
the [Failure Diagnostics guide](/guides/diagnostics/) for details on how Bivvy
identifies errors and generates fix suggestions.

## JSON Output

Pass `--json` to print a single JSON object to stdout when the run finishes. `--json` overrides `--verbose` and `--quiet`, and never opens interactive prompts.

The report includes:

- Overall run status (`completed`, `failed`, `blocked`, or `interrupted`) and `exit_code`.
- The starting git `tree_id` (or `null` outside a git repository) and the session `log_path` (or `null` if logging is disabled).
- A `steps` array with each step's `decision` (`passed`, `failed`, `reused_recorded_result`, `blocked`, `waiting_for_slot`, `skipped`, `cancelled`, or `dry_run`), `ran`, `decision_reason`, `block_reason`, timing, exit code, and masked output.

When a step reuses a recorded result, `decision_reason` says why, for example `step inputs unchanged relative to main baseline 1a2b3c4d5e6f` or `reused passed result for tree 1a2b3c4d5e6f`.

Other top-level fields:

| Field | Meaning |
|-------|---------|
| `run_id` | ID of this run |
| `workflow`, `environment` | What ran (`workflow` is `null` when running steps directly with `--step`) |
| `started_at`, `finished_at`, `duration_ms` | When the run started and finished, and how long it took in milliseconds |
| `config_hash` | Fingerprint of the configuration used |
| `total_steps`, `executed_steps`, `skipped_steps`, `failed_steps`, `blocked_steps` | Step counts |
| `resume_token` | Token for resuming the run, or `null` |

Each step also has:

| Field | Meaning |
|-------|---------|
| `status` | `completed`, `failed`, `skipped`, `blocked`, `timed_out`, `cancelled`, `waiting_for_slot`, or `pending` (never reached) |
| `planned_action` | What Bivvy planned before running: `run`, `skip_completed`, `skip_explicit`, `skip_dependency`, `skip_environment`, `skip_resumed`, `skip_not_selected`, or `block` |
| `block_reason` | `precondition_failed`, `dependency_failed`, `dependency_unsatisfied`, `run_locked`, `requirement_not_met`, `slot_unavailable`, or `required_steps_not_passed` |
| `skip_reason` | Why the step was skipped, or `null` |
| `attempts` | How many times the step was tried |
| `command` | The command (`[SENSITIVE]` for sensitive steps) |
| `timeout` | The step's time limit in seconds, or `null` |
| `depends_on` | The steps it depends on directly |

A step stopped by `timeout` or `no_output_timeout` has `status: "timed_out"` and `decision: "failed"`.

If the run cannot finish, Bivvy writes one JSON error object to stderr instead and exits with the matching code:

| Field | Meaning |
|-------|---------|
| `error` | Always `true` |
| `code` | The exit code |
| `kind` | `config`, `detect`, `template`, `blocked`, `engine`, or `internal` |
| `message` | What went wrong |
| `details` | Extra details, or `null` |

## Non-Interactive Runs

When `--non-interactive` or `--json` is set, Bivvy never waits for keyboard input, even inside a terminal:

- Steps that would ask to re-run reuse their earlier result instead.
- Steps that would ask for confirmation (`confirm`, `sensitive`, or `auto_run: false`) run without asking.
- Step prompts use their `default`. A prompt with no default stops the run with exit code `1` and the error `Prompt '<key>' requires a value in non-interactive mode. Set via env var, template input, or provide a default.`
- Failed steps stay failed. No recovery menu is shown.
- A new remote config, script, or template source URL stops the run with exit code `2`. Pass `--trust` to approve it.

## Exit Codes

| Code | Meaning |
|------|---------|
| 0 | All steps completed, reused a recorded result, or were skipped |
| 1 | One or more steps failed during execution |
| 2 | Configuration not found or invalid |
| 3 | Project folder could not be found or read |
| 5 | Template could not be resolved |
| 6 | One or more steps were blocked and could not run (for example, a missing [`requires_passed`](../configuration/steps.md#requiring-passed-steps-across-runs-requires_passed) prerequisite, a failed precondition, an unsatisfied dependency, an unmet requirement, no free run slot, or another run holding the step's [run lock](../configuration/steps.md#run-lock)) |
| 10 | Unexpected internal error |
| 130 | Interrupted (Ctrl+C) or cancelled with `bivvy cancel` |
