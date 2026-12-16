---
title: bivvy cancel
description: Stop an active locked run in the current worktree
---

# bivvy cancel

Stops an active locked run in the current worktree, terminates its process tree immediately, records the run as cancelled, and removes the lock.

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

When no matching run is active, JSON output sets `cancelled` to `false` and includes `reason` (`"no_active_run"`, `"workflow_mismatch"`, or `"step_mismatch"`).

## Flags

| Flag | Short | Description |
|------|-------|-------------|
| `--workflow <WORKFLOW>` | `-w` | Cancel only if the active run belongs to this workflow |
| `--step <STEP>` | | Cancel only if the active run is executing this step |
| `--json` | | Output result as JSON |

## Behavior

- Stops the running step and all of its child processes immediately.
- Records the step and workflow run as cancelled, never as passed or failed.
- Does not run `after` hooks, retries, or subsequent steps in the workflow.
- Removes the worktree lock file and ignores stale locks left by crashed processes.
