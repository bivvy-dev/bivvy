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

```bash
bivvy run -w ci
```

## Options

| Option | Short | Description |
|--------|-------|-------------|
| `--workflow` | `-w` | Workflow to run (default: "default") |
| `--only` | | Run only specified steps (comma-separated) |
| `--skip` | | Skip specified steps (comma-separated) |
| `--skip-behavior` | | How to handle skipped dependencies |
| `--force` | `-f` | Force re-run of specified steps (comma-separated) |
| `--force-all` | | Force re-run of every step, bypassing `satisfied_when`, `check`/`checks`, the rerun window, and step-level behavior configuration. Preconditions are still enforced |
| `--fresh` | | Discard all persisted satisfaction records and evaluate every step from scratch |
| `--resume` | | Resume interrupted run |
| `--save-preferences` | | Save prompt answers |
| `--dry-run` | | Preview without executing |
| `--env` | `-e` | Set active environment (e.g., `ci`, `staging`) |
| `--diagnostic-funnel` | | Force diagnostic analysis on (overrides config) |
| `--no-diagnostic-funnel` | | Disable diagnostic analysis, use legacy pattern matching |
| `--non-interactive` | | Use defaults, never show prompts |
| `--json` | | Output a single JSON report on stdout, never show prompts |
| `--ci` | | Deprecated: use `--non-interactive` and `--env ci` instead |

## Skip Behaviors

When using `--skip`, you can control how dependents are handled:

- `skip_with_dependents` (default): Skip the step and all its dependents
- `skip_only`: Skip only this step, attempt to run dependents
- `run_anyway`: Don't actually skip, run the step anyway

## Examples

Run only database setup:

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

Discard cached satisfaction state and re-evaluate every step from scratch
(unlike `--force-all`, this still consults each step's check configuration —
it just doesn't trust previous "satisfied" records):

```bash
bivvy run --fresh
```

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
- The run is non-interactive (`--non-interactive`, `--ci`) or auto-detected CI — see [CI Integration](/guides/ci-integration/)
- Output mode is `silent`

## Configuration Loading

`bivvy run` performs a two-phase load. Phase 1 reads only `.bivvy/config.yml` to resolve the workflow name (honoring the active environment's `default_workflow`). Phase 2 then walks the full resolution chain — `extends:` → `~/.bivvy/config.yml` → `.bivvy/config.yml` → `.bivvy/steps/*.yml` → the named `.bivvy/workflows/<name>.yml` → `.bivvy/config.local.yml` — with only the requested workflow file in the chain. Sibling workflow files are not parsed, so a malformed neighbor cannot break a run of an unrelated workflow. See [Portable Workflow Files](../configuration/workflows.md#portable-workflow-files) for the full resolution order.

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

If a run cannot start because of a configuration or template error, Bivvy writes a JSON error object to stderr and exits with the matching error code.

## Non-Interactive Runs

When `--non-interactive` or `--json` is set, Bivvy never waits for keyboard input. Confirmation prompts, sensitive-step checks, rerun prompts, and failure recovery menus are skipped automatically, even inside a terminal.

## Exit Codes

| Code | Meaning |
|------|---------|
| 0 | All steps completed, reused a recorded result, or were skipped |
| 1 | One or more steps failed during execution |
| 2 | Configuration not found or invalid |
| 3 | Project folder could not be found or read |
| 5 | Template could not be resolved |
| 6 | One or more steps were blocked and could not run (for example, a missing `requires_passed` prerequisite, a failed precondition, an unsatisfied dependency, an unmet requirement, or an active worktree run lock) |
| 10 | Unexpected internal error |
| 130 | Interrupted (Ctrl+C) or cancelled with `bivvy cancel` |
