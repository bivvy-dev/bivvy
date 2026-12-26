---
title: Configuration Reference
description: Complete field reference for all Bivvy configuration types
---

# Configuration Reference

Complete reference for every configurable field in Bivvy. See the annotated YAML files for copy-paste examples:

- [config-reference.yml](config-reference.yml) - full `.bivvy/config.yml` reference
- [template-reference.yml](template-reference.yml) - full custom template reference

## Config File (`.bivvy/config.yml`)

### Top-Level Fields

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `app_name` | string | - | Display name for the project |
| `settings` | [Settings](#settings) | `{}` | Global defaults |
| `steps` | map of [Step](#step) | `{}` | Named setup tasks |
| `workflows` | map of [Workflow](#workflow) | `{}` | Step sequences |
| `template_sources` | list of [TemplateSource](#template-source) | `[]` | Remote template registries |
| `secrets` | map of [Secret](#secret) | `{}` | External secret providers |
| `requirements` | map of [CustomRequirement](#custom-requirement) | `{}` | Custom requirement definitions |
| `vars` | map of [VarDefinition](#var-definition) | `{}` | User-defined variables for interpolation |
| `extends` | list of [Extends](#extends) | - | Remote base configs to inherit |
| `scripts` | map of [Script](#script) | `{}` | Remote script files fetched for steps to run |

### Settings

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `defaults.output` | `verbose` \| `quiet` \| `silent` | `verbose` | Output verbosity |
| `logging` | bool | `true` | Enable JSONL event logging to `~/.bivvy/logs/`. See [Event log](../guides/event-log.md). |
| `log_retention_days` | int | `30` | Max age of log files in days. See [Event log](../guides/event-log.md#retention). |
| `log_retention_mb` | int | `500` | Max total size of log files in MB. See [Event log](../guides/event-log.md#retention). |
| `env` | map | `{}` | Global environment variables |
| `env_file` | path | - | Global env file to load |
| `secret_env` | list | `[]` | Additional patterns to mask in output |
| `parallel` | bool | `false` | Start independent steps at the same time. See [Parallel Execution](../configuration/settings.md#parallel-execution). |
| `max_parallel` | int | `4` | Max concurrent steps when `parallel` is on. Values below `1` are treated as `1`. |
| `history_retention` | int | `50` | Execution history entries to keep |
| `diagnostic_funnel` | bool | `true` | Use diagnostic funnel pipeline for step failure recovery |
| `auto_update` | bool | `true` | Enable automatic background updates |
| `default_rerun_window` | string | - | Global default rerun window for all steps (e.g., `"4h"`, `"30m"`, `"7d"`) |
| `default_environment` | string | - | Default environment when `--env` is not set |
| `environments` | map of [EnvironmentConfig](#environment-config) | `{}` | Custom environment definitions |
| `defaults` | [Defaults](#defaults) | `{}` | Default values for step behavior flags |
| `run_slots` | [RunSlots](#run-slots) | `{}` | Machine-wide run-slot budget and pre-run disk/load checks |
| `state` | [State](#state) | `{}` | State storage mode (`folder` or `tree`) and result key configuration |

### State

Controls where step state is stored and what decides whether a recorded result matches. See [Tree-Keyed State and Shared Baselines](../configuration/settings.md#tree-keyed-state-and-shared-baselines).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `mode` | `folder` \| `tree` | `folder` | `folder` keeps state for each project folder; `tree` (alias `shared`) shares step results across every worktree (separate checkout) of a git repository |
| `baseline_branch` | string | `"main"` | Branch whose clean passing runs update each step's shared baseline |
| `max_entries` | int | `500` | Most recorded results kept for each step. The oldest are removed first, and the current baseline is always kept. Minimum `1`. |
| `key.platform` | bool | `true` | Include `{os}-{arch}` in the result key |
| `key.settings` | bool | `true` | Include the step's command, hooks, YAML environment variables, `env_file` path, `requires_sudo`, and `input_files` in the result key |
| `key.environment` | bool | `false` | Include the active Bivvy environment name in the result key |
| `key.workflow` | bool | `false` | Include the workflow name in the result key |
| `key.env` | list | `[]` | Extra environment variable names whose values are hashed into the key |
| `key.commands` | list | `[]` | Commands whose output is included in the key (for example `rustc --version`). They run in the project folder. If one fails, Bivvy runs the step and does not save its result, so steps that list it in `requires_passed` stay blocked. |

### Run Slots

Machine-wide limit on how much work runs at once, plus disk space and load checks before each step. See [Machine-Wide Run Slots and Resource Checks](../configuration/settings.md#machine-wide-run-slots-and-resource-checks).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `budget` | int | - | Total slot budget (`>= 1` when set; omit to turn off slot limits) |
| `wait_timeout` | int \| string | unlimited | Maximum wait time (seconds, or `"500ms"`, `"30s"`, `"5m"`, `"1h"`). `0` fails right away without waiting. `"none"` waits until a slot is free or the check passes. |
| `disk.min_free` | int \| string | - | Minimum free disk space required before running (bytes or `"500MiB"`, `"10GiB"`, `"10GB"`) |
| `disk.path` | path | project root | Filesystem path to check |
| `disk.action` | `refuse` \| `delay` | `refuse` | Block immediately (`refuse`) or wait (`delay` / `wait`) |
| `load.max` | number | - | Maximum allowed 1-minute system load average (positive number; checked on macOS/Linux, skipped with a warning on Windows) |
| `load.action` | `refuse` \| `delay` | `refuse` | Block immediately (`refuse`) or wait (`delay` / `wait`) |

### Defaults

Project-wide (or system-wide) defaults for step behavior. Step-level settings override these, and workflow `overrides` override step-level settings.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `auto_run` | bool | `true` | Whether steps auto-run when the pipeline says they need to run. When `false`, the user is prompted before each step executes. |
| `prompt_on_rerun` | bool | `false` | Whether to prompt before re-running a recently completed step. When `false`, recently-completed steps are silently skipped. |
| `rerun_window` | string | `"4h"` | Default rerun window for all steps. Accepts duration strings: `"4h"`, `"30m"`, `"7d"`, `"0"`/`"never"`, `"forever"`. |
| `timeout` | int \| string | - | Default wall-clock timeout for all steps (seconds, or `"500ms"`, `"30s"`, `"5m"`, `"1h"`, `"1d"`; `0`, `"none"`, or `"off"` turns it off). |
| `no_output_timeout` | int \| string | - | Default no-output watchdog limit for all steps (seconds, or `"500ms"`, `"30s"`, `"5m"`, `"1h"`, `"1d"`; `0`, `"none"`, or `"off"` turns it off). |
| `after_always` | bool | `false` | Run step `after` hooks even when a step fails, stops in a `before` hook, or is cancelled |
| `slot_weight` | int \| `"all"` | `1` | Default machine-wide run-slot weight for steps when `settings.run_slots.budget` is set |
| `reuse_recorded_result` | bool | mode default | Return recorded tree-keyed passing results without re-running (`true` by default in `tree` mode, `false` in `folder` mode) |

### Step

At minimum, a step needs either `command` or `template`.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `command` | string | - | Shell command to execute |
| `template` | string | - | Template name from registry |
| `inputs` | map | `{}` | Inputs to pass to template |
| `title` | string | step key | Display title |
| `description` | string | - | Human-readable description |
| `depends_on` | list | `[]` | Steps that must run first |
| `check` | [Check](#check) | - | Single check (presence, execution, change) |
| `checks` | list of [Check](#check) | `[]` | Multiple checks (implicit all) |
| `satisfied_when` | list of [SatisfactionCondition](#satisfaction-condition) | `[]` | Conditions declaring step fulfilled (inline checks or refs to named checks). All must pass. Takes priority over `check`. |
| `precondition` | [Check](#check) | - | Gate that must pass before step runs (not bypassed by `--force` or `--force-all`) |
| `skippable` | bool | `true` | User can skip interactively |
| `required` | bool | `false` | Cannot be skipped |
| `auto_run` | bool | - | Auto-run when pipeline says step needs to run. `None` = use global default. |
| `confirm` | bool | `false` | Always prompt user before running (never auto-runs) |
| `prompt_on_rerun` | bool | `false` | Ask before re-running a step satisfied only by a recent successful run |
| `allow_failure` | bool | `false` | Continue workflow on failure |
| `retry` | int | `0` | Retry attempts on failure |
| `env` | map | `{}` | Step-specific env vars |
| `env_file` | path | - | Env file for this step |
| `env_file_optional` | bool | `false` | Don't fail if env file missing |
| `required_env` | list | `[]` | Env vars that must be set |
| `prompts` | list of [Prompt](#prompt) | `[]` | Interactive prompts |
| `output` | [StepOutput](#step-output) | - | Output settings override |
| `rerun_window` | string | - | How long a previous run counts as "recent enough" (e.g., `"4h"`, `"30m"`, `"7d"`, `"0"`/`"never"`, `"forever"`) |
| `sensitive` | bool | `false` | Hide command and suppress output |
| `force` | bool | `false` | Always re-run, bypassing `check`/`checks`/`satisfied_when` (equivalent to listing the step in `--force` on every run; preconditions still apply) |
| `run_lock` | bool | `false` | Let only one locked step run at a time in this worktree, across all runs. `bivvy status --active` shows it and `bivvy cancel` can stop it. See [Run Lock](../configuration/steps.md#run-lock). |
| `slot_weight` | int \| `"all"` | `1` | Machine-wide run slots the step uses while it runs (`0` uses no slots). `weight` is another name for this field. |
| `timeout` | int \| string | - | Maximum wall-clock duration before stopping the step and its child processes as failed (seconds, or `"500ms"`, `"30s"`, `"5m"`, `"1h"`, `"1d"`; `0`, `"none"`, or `"off"` turns it off) |
| `no_output_timeout` | int \| string | - | Maximum duration without stdout or stderr output before stopping the step and its child processes as failed (seconds, or `"500ms"`, `"30s"`, `"5m"`, `"1h"`, `"1d"`; `0`, `"none"`, or `"off"` turns it off) |
| `input_files` | list | `[]` | File globs (with optional `!` exclusions) judged against the shared baseline when `settings.state.mode` is `tree` (alias `input_globs`) |
| `result_key` | object | - | Extra inputs for this step's recorded result: `env` (variable names), `commands` (their output counts), and `files` (default `true`; `false` ignores file changes). See [Result Key Inputs](../configuration/steps.md#result-key-inputs-result_key). |
| `requires_passed` | list \| object | - | Named steps that must have passed on their current inputs before this step may run (checked on every run including `--only`; hard by default unless `{ steps: [...], hard: false }`) |
| `reuse_recorded_result` | bool | mode default | Return a recorded passing result from tree-keyed state without re-running when this step's inputs already passed |
| `requires_sudo` | bool | `false` | Needs elevated permissions |
| `before` | list | `[]` | Commands to run before step |
| `after` | list | `[]` | Commands to run after step |
| `after_always` | bool | - | Run `after` hooks regardless of step outcome (`None` inherits workflow or global default `false`) |
| `tools` | list | `[]` | System-level prerequisites (alias: `requires`) |
| `only_environments` | list | `[]` | Limit step to these environments (empty = all) |
| `environments` | map of [StepEnvironmentOverride](#step-environment-override) | `{}` | Per-environment field overrides |

### Check

Tagged union - the `type` field determines which other fields apply. All check types accept an optional `name` field for referencing from [`satisfied_when`](#satisfaction-condition).

#### Presence Check

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `type` | `"presence"` | - | **Required** |
| `name` | string | - | Optional name for `satisfied_when` refs |
| `target` | string | - | File path or binary name |
| `kind` | `file` \| `binary` \| `custom` | inferred | Inferred from `target` if omitted: paths with `/`, `.`, or `~` are `file`; simple names are `binary` |
| `command` | string | - | Command for `kind: custom` (exits 0 = present) |

#### Execution Check

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `type` | `"execution"` | - | **Required** |
| `name` | string | - | Optional name for `satisfied_when` refs |
| `command` | string | - | **Required.** Shell command to run |
| `validation` | `success` \| `truthy` \| `falsy` | `success` | How to interpret the result. `success` = exit 0; `truthy` = exit 0 with non-empty stdout; `falsy` = exit 0 with empty stdout, or exit non-zero |

#### Change Check

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `type` | `"change"` | - | **Required** |
| `name` | string | - | Optional name for `satisfied_when` refs |
| `target` | string | - | **Required.** File path, glob pattern, or command to hash |
| `kind` | `file` \| `glob` \| `command` | `file` | Target type |
| `on_change` | `proceed` \| `fail` \| `require` | `proceed` | What a detected change means: `proceed` = step should run; `fail` = unexpected drift; `require` = records `require_step` in the check result. `require` does not currently change what Bivvy runs - the check reaches no verdict either way |
| `require_step` | string | - | Step named in the check result when `on_change: require` and a change is detected |
| `baseline` | `each_run` \| `first_run` | `each_run` | When the baseline hash is updated |
| `baseline_snapshot` | string | - | Compare against a named snapshot instead of run-based baseline |
| `baseline_git` | string | - | Compare against content at a git ref |
| `size_limit` | int \| `null` | `52428800` (50 MB) | Max total bytes before refusing to hash. `null` = no limit |
| `scope` | `project` \| `workflow` | `project` | Baseline isolation scope |

#### Combinator Checks

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `type` | `"all"` or `"any"` | - | **Required** |
| `name` | string | - | Optional name for `satisfied_when` refs |
| `checks` | list of [Check](#check) | - | **Required.** Sub-checks to evaluate |

`all`: every sub-check must pass. `any`: at least one sub-check must pass.

Sub-checks that cannot reach a verdict (for example a `change` check on a file
that does not exist) are neither passes nor failures. `all` still fails as soon
as one sub-check definitely fails, but if none fail and any were undecided the
combinator reports no verdict. `any` still passes as soon as one sub-check
passes, but if every branch was undecided it reports no verdict rather than a
failure. In both cases Bivvy moves on to the next satisfaction signal.

### Satisfaction Condition

Used in the step's `satisfied_when` list. Each entry is one of:

| Form | Fields | Description |
|------|--------|-------------|
| Inline check | Same fields as [Check](#check) | Evaluated directly |
| Named ref | `ref: <name>` | Reference a named check. Unqualified names resolve on the same step; `step_name.check_name` references another step's check |

All conditions must pass for the step to be satisfied. When `satisfied_when` is present, it takes priority over `check` -- a failing `satisfied_when` prevents the step from being skipped even if `check` would pass.

### Prompt

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `key` | string | **required** | Unique key (used in `${key}` interpolation) |
| `question` | string | **required** | Question to display |
| `type` | `select` \| `multiselect` \| `confirm` \| `input` | **required** | Prompt type |
| `options` | list of `{label, value}` | `[]` | Choices (for select/multiselect) |
| `default` | varies | - | Default value |

### Step Output

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `default` | `verbose` \| `quiet` \| `silent` | - | Output mode for this step |

### Workflow

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `description` | string | - | Human-readable description |
| `steps` | list of string or `{ workflow: <name> }` | `[]` | Ordered step names and/or included workflows to execute. See [Including Other Workflows](../configuration/workflows.md#including-other-workflows). |
| `overrides` | map of [StepOverride](#step-override) | `{}` | Per-step behavior overrides |
| `settings` | [WorkflowSettings](#workflow-settings) | - | Workflow-level settings |
| `auto_run_steps` | bool | - | Override `auto_run` for all steps in this workflow. Individual step overrides take precedence. |
| `env` | map | `{}` | Workflow-level env vars |
| `env_file` | path | - | Workflow-level env file |
| `force` | list | `[]` | Steps to always force when this workflow runs (unioned with CLI `--force`); each entry must reference a defined step |
| `force_all` | bool | `false` | Force every step in this workflow, equivalent to `--force-all` (preconditions still apply) |

### Step Override

Used inside `workflows.<name>.overrides.<step>` to tweak step behavior for a specific workflow.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `auto_run` | bool | - | Override step's `auto_run` flag |
| `prompt_on_rerun` | bool | - | Override step's `prompt_on_rerun` flag |
| `rerun_window` | string | - | Override step's `rerun_window` |
| `run_lock` | bool | - | Override step's `run_lock` flag |
| `timeout` | int \| string | - | Override step's `timeout` limit (seconds, or `"500ms"`, `"30s"`, `"5m"`, `"1h"`, `"1d"`; `0`, `"none"`, or `"off"` turns it off) |
| `no_output_timeout` | int \| string | - | Override step's `no_output_timeout` watchdog (seconds, or `"500ms"`, `"30s"`, `"5m"`, `"1h"`, `"1d"`; `0`, `"none"`, or `"off"` turns it off) |
| `after_always` | bool | - | Override step's `after_always` flag |
| `slot_weight` | int \| `"all"` | - | Override step's `slot_weight`. `weight` is another name for this field. |
| `input_files` | list | - | Override the files that affect the step's recorded result (alias `input_globs`) |
| `result_key` | object | - | Replace the step's `result_key` |
| `requires_passed` | list \| object | - | Override the steps that must have passed first |
| `reuse_recorded_result` | bool | - | Override whether a recorded pass is reused |

> **Note:** The schema also accepts `skip_prompt` (bool) and `required` (bool)
> for backward compatibility, but these fields are not read by the runner.
> Setting them on a workflow override has no effect. To mark a step as
> non-skippable, set `required: true` on the step itself; to always prompt
> before a step runs, set `confirm: true` on the step itself.

### Workflow Settings

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `non_interactive` | bool | `false` | Force non-interactive mode |
| `after_always` | bool | - | Default `after_always` setting for steps in this workflow |

### Template Source

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `url` | string | **required** | URL to template repository |
| `priority` | int | `100` | Lower = higher priority |
| `timeout` | int | `30` | Network timeout (seconds) |
| `cache` | [Cache](#cache) | - | Legacy cache block (optional; ignored because HTTP sources always check the server for changes on every run) |
| `auth` | [Auth](#auth) | - | Authentication |

### Cache

Retained for compatibility with older configs. On every run, Bivvy asks the server whether each remote template file has changed since the last download, with no time-based cache expiry.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `ttl` | string | - | Legacy time-to-live field (ignored) |
| `strategy` | `etag` \| `git` | `etag` | Legacy cache strategy field |

### Secret

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `command` | string | **required** | Command whose stdout is the secret |

### Environment Config

Used inside `settings.environments.<name>`.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `detect` | list of [EnvironmentDetectRule](#environment-detect-rule) | `[]` | Auto-detection rules |
| `default_workflow` | string | - | Workflow to use when this environment is active |
| `provided_requirements` | list | `[]` | Requirements assumed satisfied |

### Environment Detect Rule

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `env` | string | **required** | Environment variable name to check |
| `value` | string | - | Expected value (omit to match on presence) |

### Step Environment Override

Used inside `steps.<name>.environments.<env>`. All fields are optional - only specified fields override the base step.

| Field | Type | Description |
|-------|------|-------------|
| `title` | string | Override display title |
| `description` | string | Override description |
| `command` | string | Override shell command |
| `env` | map of string → string\|null | Override env vars (`null` removes a key) |
| `check` | [Check](#check) | Override completion check |
| `precondition` | [Check](#check) | Override precondition |
| `skippable` | bool | Override skip permission |
| `allow_failure` | bool | Override failure behavior |
| `requires_sudo` | bool | Override sudo requirement |
| `sensitive` | bool | Override sensitive flag |
| `before` | list | Override pre-step hooks |
| `after` | list | Override post-step hooks |
| `after_always` | bool | Override `after_always` flag |
| `depends_on` | list | Override dependencies |
| `tools` | list | Override system requirements (alias: `requires`) |
| `retry` | int | Override retry attempts |
| `confirm` | bool | Override confirm flag |
| `auto_run` | bool | Override auto_run flag |
| `rerun_window` | string | Override rerun window |
| `run_lock` | bool | Override run_lock flag |
| `timeout` | int \| string | Override wall-clock step timeout (seconds, or `"500ms"`, `"30s"`, `"5m"`, `"1h"`, `"1d"`; `0`, `"none"`, or `"off"` turns it off) |
| `no_output_timeout` | int \| string | Override no-output watchdog limit (seconds, or `"500ms"`, `"30s"`, `"5m"`, `"1h"`, `"1d"`; `0`, `"none"`, or `"off"` turns it off) |
| `slot_weight` | int \| `"all"` | Override machine-wide run slots the step uses. `weight` is another name for this field. |
| `input_files` | list | Override the files that affect the step's recorded result (alias `input_globs`) |
| `result_key` | object | Replace the step's `result_key` |
| `requires_passed` | list \| object | Override the steps that must have passed first |
| `reuse_recorded_result` | bool | Override whether a recorded pass is reused |

### Extends

Each entry in the top-level `extends` list loads a remote YAML config file. See [`extends:`](../configuration/index.md#extends).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `url` | string | **required** | URL to the base config (for example a GitHub Contents API URL) |
| `auth` | [Auth](#auth) | - | Optional authentication for private URLs (requires `https://`) |

### Script

Each entry in the top-level `scripts` map downloads a remote script file into the shared scripts directory under its relative key path. See [`scripts:`](../configuration/index.md#scripts).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `url` | string | **required** | URL to the script file (for example a GitHub Contents API URL) |
| `auth` | [Auth](#auth) | - | Optional authentication for private URLs (requires `https://`) |
| `executable` | bool | `true` | Mark the fetched script executable on Unix |

### Auth

Shared authentication configuration used by `extends`, `template_sources`, and `scripts`. Bivvy reads the token only from the environment variable named in `token_env`.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `type` | `bearer` \| `header` | `bearer` | Authentication header style |
| `token_env` | string | **required** | Environment variable containing the token |
| `header` | string | `X-Auth-Token` | Custom header name when `type` is `header` |

### Var Definition

Each entry in the top-level `vars` map is either a static string or a computed value.

| Form | YAML Syntax | Description |
|------|-------------|-------------|
| Static | `name: "value"` | Plain string |
| Computed | `name: { command: "..." }` | Shell command whose trimmed stdout becomes the value |

Computed variables run once at workflow start. If the command exits non-zero, the workflow fails.

Variables are resolved in priority order: prompts > preferences > vars > env > builtins.

### Custom Requirement

Used inside the top-level `requirements` map.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `check` | [CustomRequirementCheck](#custom-requirement-check) | **required** | How to verify the requirement |
| `install_template` | string | - | Template for installation |
| `install_hint` | string | - | Human-readable install instructions |

### Custom Requirement Check

Tagged union - the `type` field determines which other fields apply.

| Type | Fields | Description |
|------|--------|-------------|
| `command_succeeds` | `command` | Run command, pass on exit 0 |
| `file_exists` | `path` | Check if file/directory exists |
| `service_reachable` | `command` | Run command that probes a service |

---

## Workflow File (`.bivvy/workflows/<name>.yml`)

A self-contained workflow file. The file stem becomes the workflow name, so
`.bivvy/workflows/release.yml` defines a workflow named `release` that you
can run with `bivvy run release`.

A workflow file may carry its own step definitions, vars, and workflow
declaration. When loaded, its contents are spliced into the merged config at
the workflow-file slot of the resolution chain (between split steps and
`config.local.yml`), so steps and vars defined here override the same names
from `.bivvy/config.yml` for that run.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `description` | string | - | Human-readable description (shown in `bivvy list`) |
| `steps` | map of [Step](#step) | `{}` | Step definitions private to this workflow file |
| `vars` | map of [VarDefinition](#var-definition) | `{}` | Variables available during interpolation when this workflow runs (merged into the global vars table) |
| `workflow` | [Workflow](#workflow) | `{}` | The workflow declaration itself: ordering, env, force directives |

Note that `.bivvy/workflows/<name>.yml` is a different shape from a
`workflows.<name>` entry in `.bivvy/config.yml`. The inline form *is* a
[Workflow](#workflow); the file form wraps that under a `workflow:` key and
adds optional `description`, `steps`, and `vars`.

---

## Template File (`.bivvy/templates/steps/<name>.yml`)

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `name` | string | **required** | Unique template name |
| `description` | string | **required** | Human-readable description |
| `category` | string | **required** | Category (`ruby`, `node`, `custom`, etc.) |
| `version` | string | `"1.0.0"` | Semantic version |
| `min_bivvy_version` | string | - | Minimum Bivvy version required |
| `platforms` | list | `[macos, linux, windows]` | Supported platforms |
| `detects` | list of [Detection](#detection) | `[]` | Auto-detection rules for `bivvy init` |
| `inputs` | map of [TemplateInput](#template-input) | `{}` | Parameterized inputs |
| `step` | [TemplateStep](#template-step) | **required** | Step definition |
| `environment_impact` | [EnvironmentImpact](#environment-impact) | - | Shell environment side effects |

### Detection

| Field | Type | Description |
|-------|------|-------------|
| `file` | string | Suggest template if this file exists |
| `command` | string | Suggest template if this command exits 0 |

### Template Input

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `description` | string | **required** | Human-readable description |
| `type` | `string` \| `number` \| `boolean` \| `enum` | **required** | Input type |
| `required` | bool | `false` | Must be provided |
| `default` | varies | - | Default value |
| `values` | list | `[]` | Valid values (for `enum` type) |

### Template Step

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `title` | string | - | Display title (supports `${input}`) |
| `description` | string | - | Description |
| `command` | string | - | Command (supports `${input}`) |
| `check` | [Check](#check) | - | Single completion check |
| `checks` | list of [Check](#check) | `[]` | Multiple completion checks |
| `env` | map | `{}` | Environment variables |

### Environment Impact

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `modifies_path` | bool | `false` | Step modifies PATH |
| `shell_files` | list | `[]` | Shell config files affected |
| `path_additions` | list | `[]` | Paths added to PATH |
| `note` | string | - | Note displayed after completion |
