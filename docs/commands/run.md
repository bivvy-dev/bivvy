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
| `--force` | `-f` | Run the listed steps (comma-separated) without asking, whatever `satisfied_when`, `check`/`checks`, and recorded results say |
| `--force-all` | | Do the same for every step. Preconditions and `requires_passed` still apply |
| `--fresh` | | Ignore [recorded results](../configuration/state.md#recorded-results) for this run. Steps whose `check` or `satisfied_when` passes are still skipped |
| `--resume` | | Resume interrupted run |
| `--save-preferences` | | Save prompt answers |
| `--dry-run` | | Preview without executing |
| `--env` | `-e` | Set active environment (e.g., `ci`, `staging`) |
| `--diagnostic-funnel` | | Force diagnostic analysis on (overrides config) |
| `--no-diagnostic-funnel` | | Disable diagnostic analysis, use legacy pattern matching |
| `--non-interactive` | | Use defaults, never show prompts |
| `--json` | | Output a single JSON report on stdout, never show prompts |
| `--verbose` | `-v` | Show all output, and why each step runs |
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

Run every step in the workflow, whatever its checks and earlier results say.
Preconditions and `requires_passed` still apply:

```bash
bivvy run --force-all
```

Run without using recorded results. Unlike `--force-all`, this still skips steps
whose `check` or `satisfied_when` passes:

```bash
bivvy run --fresh
```

Each step that runs records its new result. `requires_passed` still applies.

Preview what would run. A dry run asks nothing, installs nothing, and does not say which [tools are missing](../configuration/requirements.md#when-bivvy-looks-for-a-tool):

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

To see why each step runs, use `--verbose`:

```bash
bivvy run --verbose
```

A line below the name of each step that runs then says why:

```text
[1/2] lint
      Reason: inputs changed since the last run in this folder
```

The line only shows with the flag, not with `output: verbose` in your config. `--json`
reports the reason too, as `decision_reason`.

At the end, the summary says why other steps did not run:

- `Already passed`: the step passed before with the same [inputs](../configuration/state.md#recorded-results).
- `Check passed`: the step's `check` passed.
- `Already satisfied`: the step's `satisfied_when` conditions passed.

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
- A `steps` array with each step's `decision` (see below), `ran`, `decision_reason`, `block_reason`, timing, exit code, and masked output.

Each step has one `decision`:

| `decision` | Meaning |
|------------|---------|
| `passed` | The step ran and passed |
| `failed` | The step ran and failed |
| `reused_recorded_result` | The step did not run, because it already passed with the same [inputs](../configuration/state.md#recorded-results) |
| `satisfied` | The step did not run, because its `check` or `satisfied_when` passed. This is not a recorded pass. |
| `skipped` | The step was left out or left alone. See `skip_reason`. |
| `blocked` | The step could not run. See `block_reason`. |
| `waiting_for_slot` | The step is waiting for a run slot |
| `cancelled` | The step was stopped while it ran |
| `dry_run` | This is a `--dry-run`, so nothing ran. A real run may still skip the step. |

`decision_reason` explains the decision in words, also for steps that ran. For example:

- `no recorded result for the current inputs`
- `inputs changed since the last run in this folder`
- `inputs changed during the last run in this folder: build/version.txt`
- `passed 5 minutes ago with the same inputs`
- `check failed: ✗ node_modules not found`
- `the step's rerun window has passed`
- `forced`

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
| `skip_reason` | `completed` (reused a recorded result), `satisfied` (its own check passed), `prompt_policy` ([`prompt_on_rerun`](../guides/auto-run.md#prompt_on_rerun) is set and nobody can be asked), or another reason, such as `skip_flag` or `dependency_skipped`. `null` if the step was not skipped. |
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

- A step with [`prompt_on_rerun: true`](../guides/auto-run.md#prompt_on_rerun) that succeeded recently is not run again, even if its inputs changed. If they changed, this does not count as a pass. This does not apply with `settings.state.mode: tree`.
- Steps that would ask for confirmation (`confirm`, `sensitive`, or `auto_run: false`) run without asking.
- Step prompts use their `default`. A prompt with no default stops the run with exit code `1` and the error `Prompt '<key>' requires a value in non-interactive mode. Give the prompt a default, or set <key> under vars. If a template asks for it, set <key> under the step's inputs.`
- Failed steps stay failed. No recovery menu is shown.
- Nothing is installed. A step whose tool is missing or whose service is not running is blocked, and so are the steps that depend on it. A tool of an inactive version manager is used without asking. See [What happens when a tool is not ready](../configuration/requirements.md#what-happens-when-a-tool-is-not-ready).
- A new remote config, script, or template source URL stops the run with exit code `2`. Pass `--trust` to approve it.

## Answer Questions With Environment Variables

When you run Bivvy in a terminal, you can answer some of its questions ahead of time. Set an environment variable named after the question and the step or tool, in capital letters. This runs a step named `deploy` without asking for its confirmation:

```bash
CONFIRM_DEPLOY=yes bivvy run
```

| Variable | Question |
|---|---|
| `CONFIRM_<STEP>` | Run a step with `confirm: true`? |
| `SENSITIVE_<STEP>` | Run a step with `sensitive: true`? |
| `AUTORUN_<STEP>` | Run a step with `auto_run: false`? |
| `RERUN_<STEP>` | Run a step with `prompt_on_rerun: true` again? |
| `INSTALL_<TOOL>` | Install a missing tool? |
| `MANAGED_INSTALL_<TOOL>` | Install a managed version when only the system's version is there? |
| `CONFIRM_FIX_<STEP>` | Run the fix you chose for a failed step? |

- For yes, use `yes`, `y`, `true`, or `1`. For no, use `no`, `n`, `false`, or `0`. Capital letters make no difference.
- Any other value stops the run with exit code `2`. The error names the variable, but not its value.
- For a question from a step's own `prompts`, use the prompt's `key` in capital letters. Bivvy passes the text on as it is.
- If a name contains a hyphen, most shells can't set the variable directly. Use `env`:

```bash
env CONFIRM_DEPLOY-APP=yes bivvy run
```

These questions can't be answered this way:

- Whether to clear the cache or the run history. Add `--force` to `bivvy cache clear` or `bivvy history --clear` instead.
- Whether to trust a new remote URL. Use `--trust` instead.

In a run where nobody can be asked, such as with `--non-interactive` or in CI, Bivvy asks nothing, so these variables have no effect. A question from a step's own `prompts` gets its `default`. For a template, set the value under `inputs`.

## Exit Codes

| Code | Meaning |
|------|---------|
| 0 | All steps completed, reused a recorded result, or were skipped |
| 1 | One or more steps failed during execution, even if other steps were blocked |
| 2 | Configuration not found or invalid |
| 3 | Project folder could not be found or read |
| 5 | Template could not be resolved |
| 6 | One or more steps were blocked and could not run (for example, a step in [`requires_passed`](../configuration/steps.md#requiring-passed-steps-across-runs-requires_passed) has not passed, a failed precondition, an unsatisfied dependency, a missing tool or stopped service, no free run slot, or another run holding the step's [run lock](../configuration/steps.md#run-lock)) |
| 10 | Unexpected internal error |
| 130 | Interrupted (Ctrl+C) or cancelled with `bivvy cancel` |
