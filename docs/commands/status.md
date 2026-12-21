---
title: bivvy status
description: Show current setup status
---

# bivvy status

Shows the current status of your setup without running anything.

## Usage

```bash
bivvy status
```

```bash
bivvy status <workflow>
```

```bash
bivvy status --json
```

```bash
bivvy status --step=name
```

```bash
bivvy status --env ci
```

Check only whether a locked run is active in this worktree.

```bash
bivvy status --active --json
```

## Arguments

| Argument | Description |
|----------|-------------|
| `<workflow>` | Optional. Show status for a specific workflow. When provided, the workflow's portable steps are loaded alongside the project-level ones, so steps bundled inside `.bivvy/workflows/<workflow>.yml` are visible. Without it, only project-level steps are shown. |

## Flags

| Flag | Description |
|------|-------------|
| `--active` | Report only whether a locked run is active in this worktree |
| `-w, --workflow <NAME>` | Filter status for a specific workflow |
| `--json` | Output status as JSON instead of styled text |
| `--step <name>` | Show status for a specific step only |
| `--env <ENV>` | Check status for a specific environment |

## Scope and Load Profile

`bivvy status` uses the same workflow resolution and configuration merge chain as `bivvy run`.

Bivvy asks you to approve each new `extends:` URL before it downloads it. With `--json`, or when no one can answer the question, an unapproved URL stops the command with exit code `2`. Pass `--trust` to approve it. See [Approve remote URLs](../configuration/index.md#approve-remote-urls).

- **No workflow argument**: shows the active environment's default workflow (`default` unless overridden by `settings.environments.<env>.default_workflow`), with steps listed in workflow order. When other workflows exist in the project, they appear in an `Other workflows:` summary line.
- **Named `<workflow>` or `-w <workflow>`**: shows that workflow's steps in workflow order, including any portable steps bundled inside `.bivvy/workflows/<workflow>.yml`.

## Example Output

```
  ⛺ MyApp — Status

  Environment: development (default)

  Last activity: 3 hours ago

  Workflow: default

  Steps:
    ✓ hello                1.2s
    ✗ world                0.8s
    ◌ database
    ⊘ ci_only              (skipped in development)
```

The `Last activity` line appears once at least one step has run or passed its satisfaction check. It reflects the most recent activity across runs, including runs where steps were already satisfied or where a run stopped before finishing.

While a step with `run_lock: true` is running, an `Active run:` line appears under `Environment:`:

```
  Environment: development (default)
  Active run: ◆ step 'test-suite' in workflow 'commit-check' (pid 12345, tree 4b825dc642cb)
```

With `settings.state.mode: tree`, every worktree of a repository shares one status. Each step shows its most recent result from any worktree, not a check of your current files. Run `bivvy run` to check the current files.

When targeting a workflow that includes other workflows (`bivvy status commit-gate`),
`Steps:` renders the nested workflow hierarchy with per-step status indicators:

```
  Workflow: commit-gate

  Steps:
    ✓ fmt                  0.4s
    workflow: rust-tests
      ✓ test-core          1.2s
      ◌ test-cli
    ◌ lint
```

If an included workflow is missing or forms a loop, its line ends with `(unknown)` or `(cycle)`. Run `bivvy lint` to see the details.

When running `bivvy status` without a workflow argument on a configuration
where any workflow includes other workflows, an additional `Workflows:`
section shows each composing workflow's nested structure alongside its step
statuses.

## Status Indicators

| Symbol | Meaning |
|--------|---------|
| `✓` | Success - step completed successfully |
| `✗` | Failed - last run failed |
| `⊗` | Cancelled - last run was cancelled before finishing |
| `◆` | Running - step currently holds the worktree run lock |
| `◌` | Pending - step hasn't been executed yet |
| `⊘` | Skipped - step is excluded in the current environment |

## Recommendations

When steps in the displayed workflow have failed, status suggests a command to re-run them in workflow order. For non-default workflows, the suggestion includes `-w <workflow>` so the command runs those steps directly.

```
Fix and re-run: `bivvy run -w commit --only=lint-check,build-check`
```

When steps haven't been run yet, status suggests running the remaining steps:

```
Run `bivvy run --only=database` to run remaining steps.
```

## Environment

The status output always shows the active environment and how it was resolved:

```
  Environment: ci (detected via CI)
```

Use `--env` to check status for a different environment. Steps with
`only_environments` restrictions will show as skipped when they don't apply.

## Requirements

When steps have `requires` entries, the status output includes a requirements
section:

```
  Requirements:
    ✓ ruby                  available
    ✓ node                  available
    ✗ postgres              not running (start with: brew services start postgresql@16)
    ⚠ python                System Python detected
```

## JSON Output

Use `--json` for machine-readable output:

```bash
bivvy status --json
```

```json
{
  "app_name": "MyApp",
  "environment": {
    "name": "development",
    "source": "default"
  },
  "steps": [
    {
      "name": "hello",
      "status": "success",
      "last_run": "2026-03-30T10:00:00+00:00",
      "duration_ms": 1200
    },
    {
      "name": "world",
      "status": "failed",
      "last_run": "2026-03-30T10:00:00+00:00",
      "duration_ms": 800
    },
    {
      "name": "database",
      "status": "pending"
    },
    {
      "name": "ci_only",
      "status": "skipped",
      "reason": "skipped in development"
    }
  ],
  "requirements": [
    {
      "name": "node",
      "status": "satisfied"
    },
    {
      "name": "ruby",
      "status": "satisfied"
    }
  ]
}
```

The top-level keys are `app_name`, `environment`, `active_run`, `steps`, and optionally `last_activity`, `workflow`, `workflows`, and `requirements`. `steps` lists the steps in the active workflow in workflow order. `active_run` is `null`
when idle, or an object with `pid`, `workflow`, `step`, `tree`, `started_at`, and
`worktree` while a locked step is running. Per-step `last_run` and `duration_ms`
are only emitted on steps that have recorded state (`duration_ms` is omitted when a step was satisfied by its check or reused a recorded result without running its command). A step whose last run failed also includes an `error` string with the reason, such as `"Command timed out after 30m"`.

When targeting a workflow (`bivvy status <workflow> --json`), a top-level
`workflow` object is included with `name` and nested `steps` entries (where
included workflows appear as `{ "workflow": "<name>", "steps": [...] }`).
When running `bivvy status --json` without a workflow argument on a config
that uses workflow inclusion, a top-level `workflows` array is included with
the same nested structure.

Step statuses in JSON are: `"success"`, `"failed"`, `"cancelled"`, `"pending"`, or
`"skipped"`. Steps that the active environment excludes are reported with
`"status": "skipped"` and a `"reason"` string explaining the exclusion
(e.g. `"skipped in development"`). Requirement statuses are: `"satisfied"`,
`"warning"`, `"missing"`, or `"unknown"`, with an optional `"detail"` field.

## Checking for an Active Run

Use `--active` when a hook or script needs to check whether a step with [`run_lock: true`](../configuration/steps.md#run-lock) is running in the current worktree. It does not load the project configuration.

```bash
bivvy status --active
```

Bivvy prints one line, such as `Active run: step 'test-suite' in workflow 'commit-check' (pid 12345, tree 4b825dc642cb)` or `No active run.`

Add `-w <workflow>` or `--step <step>` to check for one workflow or step only. If the running step does not match, Bivvy reports no active run.

Add `--json` to get the result as JSON:

```bash
bivvy status --active --json
```

When a locked step is running:

```json
{
  "active": true,
  "pid": 12345,
  "workflow": "commit-check",
  "step": "test-suite",
  "tree": "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
  "started_at": "2026-12-16T06:46:27+00:00",
  "worktree": "/path/to/worktree"
}
```

When no locked run is active (or only a stale lock from a crashed process exists):

```json
{
  "active": false
}
```
