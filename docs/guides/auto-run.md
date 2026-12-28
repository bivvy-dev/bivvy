---
title: Auto-Run and the Decision Engine
description: How Bivvy decides whether to run, skip, or prompt for each step
---

# Auto-Run and the Decision Engine

When you run `bivvy` or `bivvy run`, the decision engine evaluates every step
in the workflow before executing it. For each step, it decides one of four
outcomes:

| Decision | What happens |
|----------|-------------|
| **Auto-run** | The step executes immediately, no prompt |
| **Skip** | The step is skipped (already satisfied) |
| **Prompt** | You are asked whether to run or skip |
| **Block** | The step cannot proceed (dependency failed, precondition failed, a required step has not passed, or a system requirement is still unmet) |

When a step is blocked, Bivvy names the specific dependency or precondition
that caused it, so you can see exactly what to fix. For example:

```
Blocked (dependency 'release-preflight' failed)
Blocked (precondition failed: git branch is main)
```

This page explains how those decisions are made and how to configure them.

## How satisfaction is determined

A step is "satisfied" when its work is already done. Bivvy looks at these in
order and stops at the first one that decides:

1. **`satisfied_when`** - If the step has conditions here, they decide alone.
   The step is satisfied only when all of them pass.

2. **`check` / `checks`** - If the check passes, the step is satisfied. If it
   fails, the step is not satisfied, and an earlier pass can't overrule it. If
   it has no verdict, such as a `change` check with nothing to compare yet,
   Bivvy goes on to the next point.

3. **Recorded results** - If the step already passed with the same files,
   command, and other [inputs](../configuration/state.md#recorded-results), it
   is satisfied.

If none of these say the work is done, the step needs to run.

## The decision flow

Bivvy goes through this list for each step when its turn comes, and stops at the
first rule that matches:

1. **Required steps** - If a step in [`requires_passed`](../configuration/steps.md#requiring-passed-steps-across-runs-requires_passed)
   has not passed on its current inputs, the step is **blocked**. If that step
   is part of the run, Bivvy runs it first. Bivvy checks this again before each
   attempt, including retries and after waiting for a run slot.
2. **Dependencies** - If a dependency failed or was blocked, the step is
   **blocked**. If you skipped a dependency that is not satisfied, the step is
   **skipped** too.
3. **Precondition** - If the step has a precondition and it does not pass, the
   step is **blocked**, even when the step is satisfied or forced.
4. **Force** - If you forced the step with `--force`, `--force-all`, or a
   workflow's `force` or `force_all`, it **runs** without asking. With
   `force: true` on the step itself, it runs too, but you are **prompted** first
   if the step sets `confirm` or `sensitive`.
5. **Satisfied** - The step is **skipped** silently, with two exceptions that
   apply only when a recorded pass is the reason:
   - The step has a [`rerun_window`](#rerun_window) and the pass is older than
     that: the step needs to run.
   - The step has [`prompt_on_rerun: true`](#prompt_on_rerun) and passed
     recently: you are **prompted**.
6. **Not satisfied** - If the step needs to run:
   - With `sensitive: true` or `confirm: true`: you are **prompted** before
     the step runs, regardless of `auto_run`.
   - With `auto_run: true` (default): the step **auto-runs**.
   - With `auto_run: false`: you are **prompted** before the step runs.

Only when a step is about to run does Bivvy look for the
[tools it needs](../configuration/requirements.md#what-happens-when-a-tool-is-not-ready).
If one is still missing after Bivvy has offered to install it, the step is
**blocked**. Steps that depend on it are blocked too.

## Configuration

### `auto_run`

Controls whether unsatisfied steps run automatically or prompt first.

```yaml
steps:
  install_deps:
    command: npm install
    auto_run: true  # default -- runs without asking
```

```yaml
steps:
  deploy:
    command: ./scripts/deploy.sh
    auto_run: false  # always ask before running
```

Set the global default under `settings.defaults`:

```yaml
settings:
  defaults:
    auto_run: true  # default for all steps
```

### `prompt_on_rerun`

Set `prompt_on_rerun: true` to be asked before Bivvy skips a step that passed
recently. The default is `false`: Bivvy skips the step without asking.

```yaml
steps:
  deploy:
    command: ./scripts/deploy.sh
    prompt_on_rerun: true  # ask before re-running
```

"Recently" means inside the step's [`rerun_window`](#rerun_window), or within
4 hours if it has none.

| Situation | What Bivvy does |
|---|---|
| The step passed recently with the same inputs | Asks whether to run it again |
| Its inputs changed | Runs it without this question |
| Its `check` or `satisfied_when` passes | Skips it without asking |
| Its `check` or `satisfied_when` fails | Runs it without this question |

**When nobody can be asked**, such as in CI or with `--json`, Bivvy does not run
a step that succeeded recently, even if its inputs changed. It leaves the step
alone and says so:

```text
prompt_on_rerun is set and nobody can be asked, so the step was not run again
```

This is not a pass. Steps that list it in
[`requires_passed`](../configuration/steps.md#requiring-passed-steps-across-runs-requires_passed)
stay blocked if its inputs changed. Steps that only list it in `depends_on`
still run. The step does run if its last run was interrupted, or if you use
`--fresh` or `--force`.

With `settings.state.mode: tree`, `prompt_on_rerun` has no effect.

Set the global default:

```yaml
settings:
  defaults:
    prompt_on_rerun: false  # default for all steps
```

### `confirm`

Some steps are destructive enough that you always want an explicit
confirmation before they run, even when `auto_run` would otherwise let them
proceed silently. Set `confirm: true` to require a yes/no confirmation
before execution:

```yaml
steps:
  database_reset:
    command: rails db:reset
    confirm: true   # always ask before running this step
```

`confirm` does not change when a step is skipped. Bivvy asks only when it is
about to run the command. It also asks when the step sets `force: true`, but not
when you force the step with `--force`, `--force-all`, or a workflow's `force`.
When nobody can be asked, the step runs. To answer ahead of time, see
[Answer Questions With Environment Variables](../commands/run.md#answer-questions-with-environment-variables).

### `rerun_window`

By default, a recorded pass does not expire: a step stays satisfied until its
inputs change. Set `rerun_window` to run a step again after some time, even if
nothing changed. This helps when a step depends on something Bivvy can't see,
such as a remote server.

```yaml
steps:
  refresh_token:
    command: ./scripts/refresh-token.sh
    rerun_window: "24h"  # run again 24 hours after the last pass

  smoke_test:
    command: ./scripts/smoke-test.sh
    rerun_window: "never"  # an earlier pass is never enough
```

Accepted values:

| Value | Meaning |
|-------|---------|
| Not set | A pass does not expire |
| `"30m"`, `"4h"`, `"7d"` | Run again when the last pass is older than this |
| `"never"` or `"0"` | An earlier pass is never enough |
| `"forever"` | A pass does not expire |

- The window only matters when a recorded pass is the reason to skip the step. A
  passing `check` or `satisfied_when` still skips it.
- Changed inputs make the step run, even inside the window. The one exception is
  [`prompt_on_rerun`](#prompt_on_rerun) when nobody can be asked. This does not
  apply with `settings.state.mode: tree`.
- To run a step every time, whatever its checks say, use
  [`force: true`](../configuration/steps.md#always-re-run-a-step) instead.

Set a window for all steps under `settings.defaults`:

```yaml
settings:
  defaults:
    rerun_window: "8h"
```

You can also use the `default_rerun_window` key (equivalent):

```yaml
settings:
  default_rerun_window: "8h"
```

Both forms live directly under `settings:`. There is no nested
`settings.execution:` block.

### `satisfied_when`

Explicit conditions that declare a step's purpose is fulfilled. When
present, they decide alone. `check` and recorded results are not used.

```yaml
steps:
  install_deps:
    command: npm install
    satisfied_when:
      - type: presence
        target: node_modules
        kind: file
```

You can refer to a named check of an earlier step:

```yaml
steps:
  install_deps:
    command: npm install
    check:
      name: deps_installed
      type: presence
      target: node_modules
      kind: file

  build:
    command: npm run build
    depends_on: [install_deps]
    satisfied_when:
      - ref: install_deps.deps_installed
      - type: presence
        target: dist/app.js
```

The other step must come earlier in the same run. If it is left out, for example
with `--only` or `--step`, the condition fails and the step runs.

All conditions must pass for the step to be considered satisfied.

## Workflow-level overrides

Workflows can override `auto_run` for all the steps they list, and individual
step overrides can fine-tune behavior further. `auto_run_steps` does not reach
the steps of
[included workflows](../configuration/workflows.md#which-settings-reach-included-steps):

```yaml
workflows:
  ci:
    steps: [install_deps, test, lint]
    auto_run_steps: true  # auto-run everything in CI

    overrides:
      install_deps:
        auto_run: false          # except this one -- prompt first
        prompt_on_rerun: false   # and skip without asking if satisfied
        rerun_window: "1h"       # run again an hour after the last pass
```

Override precedence (highest to lowest):

1. Workflow step override (`workflows.<name>.overrides.<step>`)
2. `auto_run_steps` of the workflow that lists the step
3. Step-level setting (`steps.<name>.auto_run`)
4. Global default (`settings.defaults.auto_run`)

## Forcing a re-run from the CLI

Sometimes you want to run a step (or every step) regardless of what the
decision engine thinks. Bivvy exposes three CLI flags for this:

| Flag | Effect |
|------|--------|
| `--force <step>[,<step>...]` | Run the named steps without asking, whatever `satisfied_when`, `check`/`checks`, and recorded results say. Other steps follow the normal decision flow. |
| `--force-all` | Do the same for every step in the workflow. |
| `--fresh` | Ignore recorded results for this run. Steps whose `check` or `satisfied_when` passes are still skipped. All other steps run and record new results. |

Re-run a single step even if it looks satisfied:

```bash
bivvy run --force install_deps
```

Re-run several steps in one go:

```bash
bivvy run --force install_deps,build
```

Re-run the whole workflow:

```bash
bivvy run --force-all
```

Run without using recorded results:

```bash
bivvy run --fresh
```

None of these flags bypass a failing precondition, a failed dependency, or
[`requires_passed`](../configuration/steps.md#requiring-passed-steps-across-runs-requires_passed).
Those rules mean the step can't run safely, not that it isn't needed.

## Examples

### Fast CI workflow

Auto-run everything, skip satisfied steps without asking, and run steps again
when their last pass is more than 30 minutes old:

```yaml
settings:
  defaults:
    auto_run: true
    prompt_on_rerun: false
    rerun_window: "30m"
```

### Cautious first-time setup

Prompt before every step so new team members can follow along:

```yaml
settings:
  defaults:
    auto_run: false

steps:
  install_deps:
    command: npm install
    title: Install dependencies
    check:
      type: presence
      target: node_modules
      kind: file
```

### Mixed approach

Auto-run safe steps, prompt for dangerous ones:

```yaml
steps:
  install_deps:
    command: npm install
    # auto_run defaults to true

  database_reset:
    command: rails db:reset
    auto_run: false    # always ask first
    confirm: true      # and require explicit confirmation
    rerun_window: "never"  # an earlier pass is never enough
```
