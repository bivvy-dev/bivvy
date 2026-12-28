---
title: Upgrade From 1.12.0
description: What to fix and what to expect after you upgrade from Bivvy 1.12.0
---

# Upgrade From 1.12.0

Protect your one-time steps first. Then fix what stops working, and read what you
will notice.

## Keep One-Time Steps From Running Again

Do you have a step that must run only once, such as one that fills a database? If
it relies on `rerun_window: forever`, change it before your next run.

Before, `forever` skipped the step even when your files had changed. Now a changed
file makes the step run again. Bivvy also does not use passes from 1.12.0, so the
step runs once after the upgrade.

Give the step a `check` that shows the work is done. Bivvy then skips it while the
check passes, whatever else changed:

```yaml
steps:
  seed:
    command: "bin/rails db:seed"
    check:
      type: execution
      command: "bin/rails runner 'exit User.exists?'"
```

If you can't check the work, list only the files that should make the step run
again. The step still runs once after the upgrade:

```yaml
steps:
  seed:
    command: "bin/rails db:seed"
    input_files:
      - "db/seeds.rb"
```

## Fix Your Config

Bivvy now stops with exit code `2` when it finds one of these. The error names
the step. To check your config without running it:

```bash
bivvy lint
```

### `turbo-build` and `nx-build` without `output`

Add the path of a file or folder that the build creates:

```yaml
steps:
  web:
    template: turbo-build
    inputs:
      output: apps/web/dist
```

Until you do, a run that includes this step, or a step that requires it, stops
before it does anything. Other runs still work. `bivvy lint` always reports it.

### `requires_passed` with `steps` and `hard`

Write a list of step names instead. Replace this:

```yaml
requires_passed:
  steps: [lint, review]
  hard: false
```

With this:

```yaml
requires_passed: [lint, review]
```

Nothing bypasses this list, not even `--force`. If you used `hard: false` to get
past it in some cases, set a shorter list for that workflow:

```yaml
workflows:
  quick:
    steps: [test]
    overrides:
      test:
        requires_passed: [lint]
```

### Steps that require each other

Bivvy now also finds circles that exist only in one environment or workflow. The
error shows the circle. Remove one of the steps from a `requires_passed` or
`depends_on` list in it.

### `input_files` with a wildcard outside the project

Replace a pattern such as `../shared/**` with the exact name of each file.

### `change` checks with the target `.`

Remove `baseline`, `baseline_snapshot`, `baseline_git`, `scope`, and
`size_limit` from these checks. A check on `.` now always compares with
[the step's last run](../configuration/completed-checks.md#watch-all-of-a-steps-inputs).

## Fix Tools That Bivvy Installed From `install_hint`

Before, Bivvy ran the `install_hint` of a requirement as a command. Now it only
shows the hint. To let Bivvy install the tool, move the command to
`install_command`:

```yaml
requirements:
  graphviz:
    check:
      type: command_succeeds
      command: "dot -V"
    install_command: "brew install graphviz"
```

## Fix Steps That Use Templates

Before, Bivvy ignored the checks and preconditions written in templates. Now they
decide. `bivvy lint` warns about the first two:

- **You replaced a template's `command`.** The template's checks may not fit your
  command. [Set your own checks](../templates/index.md#replace-the-command).
- **You set a `check` on `laravel-setup`.** It is ignored until you also set
  [`satisfied_when: []`](../templates/index.md#replace-the-checks).
- **A step is blocked by its template's precondition.** For example,
  `ansible-install` needs `requirements.yml`. Add what is missing, or
  [switch off the precondition](../templates/index.md#switch-off-a-precondition).

## Fix Workflows That Include Others

If one of your workflows includes another with `{ workflow: <name> }`, these
settings of the outer workflow no longer reach the included steps: `env`,
`env_file`, `settings.non_interactive`, `settings.after_always`,
`auto_run_steps`, and `force_all`. Bivvy does not warn about this.

To keep the old behavior, name each included step in the outer workflow:

```yaml
workflows:
  commit-gate:
    steps:
      - fmt
      - workflow: rust-tests
    overrides:
      test-core:
        env:
          LOG_LEVEL: warn
        non_interactive: true
        after_always: true
        auto_run: true
    force: [test-core]
```

- Copy each variable from an `env_file` into `env`. `overrides` can't name a file.
- `env` in `overrides` also replaces the step's own values. The outer workflow's
  `env` did not.

To use a setting everywhere, set it in the included workflow or in your project
settings instead. See
[Which Settings Reach Included Steps](../configuration/workflows.md#which-settings-reach-included-steps).

## Fix Scripts That Read `--json`

| Situation | 1.12.0 | Now |
|---|---|---|
| A step is skipped because its own `check` or `satisfied_when` passed | `decision: "reused_recorded_result"`, `skip_reason: "completed"` | `decision: "satisfied"`, `skip_reason: "satisfied"` |
| A step with `prompt_on_rerun: true` succeeded recently, but its inputs changed (not with `mode: tree`) | `decision: "reused_recorded_result"`, `skip_reason: "completed"` | `decision: "skipped"`, `skip_reason: "prompt_policy"` |
| A step ran | `decision_reason: null` | `decision_reason` says why it ran |

The wording of `decision_reason` also changed. See
[JSON Output](../commands/run.md#json-output) for all values.

## What You Will Notice

- **Steps run once more.** Bivvy does not use results from 1.12.0, so each step
  without a passing `check` runs again the first time.
- **A changed file makes a step run.** Before, Bivvy skipped a step for 4 hours
  after it passed, even if your files changed, unless you used `mode: tree`. To
  count only some files, set
  [`input_files`](../configuration/steps.md#input-files-input_files).
- **Bivvy can say why a step runs.** Use `bivvy run --verbose`. A line that starts with
  `Reason:` is then below the name of each step that runs.
- **Steps that use an answer ask every time.** If a step's command uses the answer to
  one of its own `prompts`, it now asks and runs in every run where you can answer.
  Before, Bivvy skipped it for 4 hours. To stop this, give the step a `check`.
- **A new folder starts over.** If you delete a project folder and clone it again to
  the same place, its steps run again. Before, Bivvy could skip them because of runs in
  the old folder. With `mode: tree`, a pass still counts if the step has no `check` that
  looks for something in the folder.
- **Bivvy needs a home folder it can write to.** If it can't save results, such as in a
  container with a read-only home folder, no step runs, and each one fails with
  `Could not save step results`. Before, the steps ran and Bivvy failed at the end. Set
  `HOME` to a folder that Bivvy can write to.
- **A pass does not expire.** Before, a step without a `check` ran again after
  4 hours. Now it stays skipped until something it uses changes. To run it again
  after some time, set [`rerun_window`](auto-run.md#rerun_window), for example
  `rerun_window: "4h"`.
- **Template steps decide better.** An install or a build runs again when its files
  change or its output is gone. See
  [When Each Template Runs](../templates/builtin.md#when-each-template-runs).
- **Audits, version bumps, `deno-install`, `pulumi-install`, and `ansible-install`
  run every time.** The Docker audit now fails if the image is not on your machine.
- **System package steps can run twice.** After an install that changed something,
  `apt-install` and similar steps run once more, and can ask for your password again.
- **`change` checks notice more.** A deleted file, a pattern such as `*.lock`, and
  the target `.` now make the step run when something changed.
- **Ignored files can count.** An ignored file that you name in `input_files` now
  makes the step run when it changes.
- **`requires_passed` works without `mode: tree`.**
- **Bivvy asks for a tool only when a step needs it.** Before, a missing tool also
  blocked a step whose `check` had passed. Now such a step is skipped.
- **Blocked steps say what is missing.** Instead of
  `Skipped (requirement not met)`, the message names the tool and what to do next.
  See [What the messages mean](../configuration/requirements.md#what-the-messages-mean).
- **Bivvy shows the command before it installs a tool.** It uses your own version
  manager and [the version your project asks for](../configuration/requirements.md#which-version-is-installed).
- **Inactive version managers work, also in CI.** If a tool is installed but its
  version manager is not set up in your shell, Bivvy uses it without asking.
- **Variables such as `INSTALL_RUBY=yes` answer Bivvy's questions.** They accept
  only yes or no values. Check that no variable in your shell has such a name by
  accident. See
  [Answer Questions With Environment Variables](../commands/run.md#answer-questions-with-environment-variables).
- **Secrets are hidden in more places.** Before, a step's live output, the event log and
  the files that Bivvy saves for `change` checks could show secret values. Now they show
  `***`, or the name of the variable. This includes values from `vars` and answers to
  `prompts` whose name looks like a secret. See
  [Secret Masking](../configuration/secrets.md).

### Delete old logs that may hold secrets

If a step printed a secret before the upgrade, it may still be in your event
logs. This deletes the logs of the current project:

```bash
bivvy history --clear
```

### If you use `prompt_on_rerun` in CI

Without `mode: tree`, a step with `prompt_on_rerun: true` that succeeded shortly
before the upgrade does not run when nobody can be asked. Steps that list it in
`requires_passed` are blocked. To record new results, run once with `--fresh`:

```bash
bivvy run --fresh
```

## Remove Settings That Do Nothing

`bivvy lint` also lists these:

- `settings.state.baseline_branch`. If it is set to `main`, `bivvy lint` does not
  list it, but you can still remove it.
- `reuse_recorded_result: true`, unless it overrides a `false` set somewhere else.
