---
title: bivvy cancel
description: Stop an active locked run in the current worktree
---

# bivvy cancel

Stops a running step that has [`run_lock: true`](../configuration/steps.md#run-lock) in this folder, along with every program it started. Bivvy records the run as cancelled, and that run exits with code `130`.

## Cancel the active run

Stop whichever locked step is currently running in this worktree.

```bash
bivvy cancel
```

## Cancel a specific workflow

Stop the active run only if it belongs to a named workflow.

```bash
bivvy cancel -w commit-check
```

## Cancel a specific step

Stop the active run only if it is executing a named step.

```bash
bivvy cancel --step test-suite
```

## Machine-readable output

Return a JSON object describing whether a run was cancelled.

```bash
bivvy cancel -w commit-check --json
```

When a run is cancelled, JSON output contains:

```json
{
  "cancelled": true,
  "pid": 12345,
  "workflow": "commit-check",
  "step": "test-suite",
  "tree": "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
  "worktree": "/path/to/worktree"
}
```

When no matching run is active, JSON output sets `cancelled` to `false` and includes `reason` (`"no_active_run"`, `"workflow_mismatch"`, or `"step_mismatch"`). When the run belongs to a different workflow or step, the JSON also includes `active_workflow`, `active_step`, and `active_pid`.

## Flags

| Flag | Short | Description |
|------|-------|-------------|
| `--workflow <WORKFLOW>` | `-w` | Cancel only if the active run belongs to this workflow |
| `--step <STEP>` | | Cancel only if the active run is executing this step |
| `--json` | | Output result as JSON |

## Behavior

- Stops the running step and all of its child processes immediately.
- Records the step and workflow run as cancelled, never as passed or failed.
- Does not retry the step or start later steps in the workflow.
- Skips the step's `after` commands, unless the step sets `after_always: true`. Then the `after` commands run first, and `bivvy cancel` waits for them to finish. Other runs stay blocked until they do.
- Run `bivvy cancel` a second time to stop `after` commands that hang. See [Run After Commands on Any Outcome](../configuration/steps.md#run-after-commands-on-any-outcome).
- Removes the lock, and ignores locks left behind by runs that crashed.

## Exit Code

`bivvy cancel` exits with code `0` whether or not a run was stopped. Check `cancelled` in the JSON output to see what happened.
