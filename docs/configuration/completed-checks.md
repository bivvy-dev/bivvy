# Checks

Checks report facts about the external world: "does this file exist?", "does this command succeed?", "has this target changed?" When a check passes, Bivvy skips the step - unless `--force` is used, a `satisfied_when` condition on the step fails, or the step's precondition fails and blocks it outright. Use `check:` for a single check or `checks:` for multiple (treated as an implicit `all`).

Checks can also be used in [`satisfied_when`](#satisfied_when) conditions, which declare when a step's purpose is already fulfilled.

> Migrating from an older config? See the [Migrate to the New Check Schema](../guides/migrate-to-checks.md) guide for converting `completed_check:`, `watches:`, and `prompt_if_complete:` to the modern fields.

## Check Types

### Presence

Confirms that a file, directory, or binary exists:

```yaml
steps:
  deps:
    command: "yarn install"
    check:
      type: presence
      target: "node_modules"
      kind: file
```

Use `kind: binary` to check for a binary on `$PATH`:

```yaml
steps:
  install_rustup:
    command: "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
    check:
      type: presence
      target: "rustup"
      kind: binary
```

Use `kind: custom` with a `command:` for more complex presence detection:

```yaml
steps:
  docker_running:
    command: "open -a Docker"
    check:
      type: presence
      kind: custom
      command: "docker info"
```

When you leave out `kind`, Bivvy guesses it from the target. A target with `/` or `.` is a file or folder. A simple name such as `rustc` is a program on your `$PATH`.

`~` does not stand for your home folder here. Write the full path instead.

Always set `kind: file` for a folder with a simple name, such as `node_modules` or `dist`. Without it, Bivvy looks for a program with that name, so the check never passes.

### Execution

Runs a command and validates the result:

```yaml
steps:
  db:
    command: "rails db:create"
    check:
      type: execution
      command: "rails db:version"
```

The `validation` field controls how the result is interpreted:

- `success` (default) -- command exits with status 0
- `truthy` -- command exits 0 and produces non-empty stdout
- `falsy` -- command exits 0 with empty stdout, or exits non-zero

This check passes only when the command prints something, so the step is skipped once there are users:

```yaml
steps:
  seed:
    command: "rails db:seed"
    check:
      type: execution
      command: "rails runner 'puts User.count if User.any?'"
      validation: truthy
```

### Change

Detects whether a file has changed since the step last succeeded. This replaces the old `watches` field:

```yaml
steps:
  deps:
    command: "yarn install"
    check:
      type: change
      target: "yarn.lock"
      on_change: proceed
```

The `on_change` field controls what happens when a change is detected:

- `proceed` (default) - the step runs. When the target is unchanged, the step is skipped.
- `fail` - the step also runs, and Bivvy reports that the target `changed unexpectedly`. When the target is unchanged, the step is skipped.
- `require` - records another step name via `require_step`

To stop a step when a file has changed, use the check as a [precondition](steps.md#preconditions) that compares with git:

```yaml
steps:
  release:
    command: "scripts/release.sh"
    precondition:
      type: change
      target: "schema.rb"
      on_change: fail
      baseline_git: main
```

`require` names a *different* step, so the check is written on the step that
observes the change and points at the step that has to do something about it:

```yaml
steps:
  deps:
    command: "yarn install"
    check:
      type: presence
      target: "node_modules"
      kind: file

  build:
    command: "yarn build"
    depends_on: [deps]
    check:
      type: change
      target: "yarn.lock"
      on_change: require
      require_step: deps
```

`require` records that the named step should run, but it does not currently
change the decision Bivvy makes about either step: the check reports no
verdict either way, so the step's [recorded results](state.md#recorded-results)
decide. Use `proceed` when you want a change to run the step again.

### When a change check has no answer

A change check can't decide when it has nothing to compare with. Then the step's [recorded results](state.md#recorded-results) decide.

| What happened to the watched file | What Bivvy does |
|---|---|
| It has never existed | No verdict. Recorded results decide. |
| The step has not succeeded yet in this folder | No verdict. Recorded results decide. |
| It existed when the step last succeeded, and is now deleted | Counts as a change, so the step runs. |
| It was deleted, and is now back | Counts as a change, so the step runs. |
| It can't be read, is larger than its `size_limit`, or its command fails | No verdict, and an earlier pass is not used. The step runs. |
| It can be compared again after that | Counts as a change, so the step runs once. |

This makes it safe to list several possible file names under `checks:`. The ones that never existed don't make the step run. If a file must exist, use a `presence` check instead.

Used as a [precondition](steps.md#preconditions), a check without a verdict blocks the step.

If a step watches a file only in one environment, the check has nothing to compare until the step has run once in that environment and folder. List such a file in the step's [`input_files`](steps.md#input-files-input_files) too, so a change to it is noticed from the start.

### Target kinds

Change checks support different target kinds:

- `file` (default) - compares one file. If the target contains `*` or `?`, Bivvy treats it as a pattern, unless a file with exactly that name exists.
- `glob` - compares all files that match a pattern
- `command` - compares the output of a command

A folder can't be compared. Use a pattern such as `src/**/*` to watch the files inside it, or `.` for [all of the step's inputs](#watch-all-of-a-steps-inputs).

```yaml
steps:
  codegen:
    command: "cargo build --build-script"
    check:
      type: change
      target: "src/**/*.proto"
      kind: glob
      on_change: proceed
```

### Baselines

A baseline is the earlier content that a change check compares with. The first
time a step with a change check runs, there is no baseline yet. That run
records one if it succeeds.

By default Bivvy records a new baseline after each successful run
(`each_run`), so the check answers "has this changed since the step last
succeeded?". It records the content from before the command started, so a file
you edit while the step is running counts as changed on the next run.

If a run fails or is interrupted, its baseline no longer proves that the work
is done. The check then has no verdict, unless the file has changed.

Use `first_run` to always compare with the content from the first successful
run:

```yaml
steps:
  check_runtime:
    command: "asdf install"
    check:
      type: change
      target: "ruby --version"
      kind: command
      on_change: proceed
      baseline: first_run
```

Once the target differs from that first content, the step runs every time until
the target changes back. If the first run could not compare the target, the
first successful run that can compare it sets the baseline.

If you delete the project folder and create it again in the same place, for
example with a new clone, `each_run` and `first_run` both start over. The first
successful run in the new folder records a new baseline. Named snapshots stay.

You can also compare against a named snapshot or a git ref instead of an earlier run:

```yaml
check:
  type: change
  target: "schema.rb"
  on_change: fail
  baseline_snapshot: v1.0     # compare against named snapshot "v1.0"
```

```yaml
check:
  type: change
  target: "schema.rb"
  on_change: fail
  baseline_git: main          # compare against content at git ref "main"
```

### Watch all of a step's inputs

Set the target to `.` to compare everything that affects the step: its
[`input_files`](steps.md#input-files-input_files), its command, and its other
[inputs](state.md#recorded-results). If you don't list `input_files`, all your
project files count.

The check compares with the step's last run in this folder:

- It passes when that run passed with the same inputs.
- It fails when that run passed with different inputs, so the step runs.
- It has no verdict when that run did not pass, or the step has not run in this folder.

With `.` you can't set `baseline`, `baseline_snapshot`, `baseline_git`,
`scope`, or `size_limit`. If you do, Bivvy stops with exit code `2` and names
the setting.

### Skip a build that is up to date

A build is up to date when its output exists and nothing it was built from has
changed. Check both:

```yaml
steps:
  build:
    command: "yarn build"
    input_files:
      - "!dist/**"
    checks:
      - type: presence
        target: "dist/app.js"
      - type: change
        target: "."
```

- Name a file the build creates, not only its folder.
- Leave the output folder out of `input_files`, as above, unless `.gitignore`
  already ignores it. Otherwise the build changes its own inputs.

The build runs when a file changes, when `dist/app.js` is missing, and in each
new checkout.

### Size Limits

Change checks refuse to hash targets larger than 50 MB by default. Override with `size_limit` (in bytes) or set to `null` for no limit:

```yaml
check:
  type: change
  target: "data/fixtures.sql"
  on_change: proceed
  size_limit: 104857600   # 100 MB
```

### Snapshot Scope

By default, all workflows in the project compare with the same earlier run. Use `scope: workflow` to keep them apart:

```yaml
check:
  type: change
  target: "Gemfile.lock"
  on_change: proceed
  scope: workflow
```

## Combinators

### all

All checks must pass (this is the default when using `checks:`):

```yaml
steps:
  deps:
    command: "yarn install"
    check:
      type: all
      checks:
        - type: presence
          target: "node_modules"
          kind: file
        - type: execution
          command: "yarn check --integrity"
```

Using `checks:` directly on the step is equivalent to wrapping in `all`:

```yaml
steps:
  deps:
    command: "yarn install"
    checks:
      - type: presence
        target: "node_modules"
        kind: file
      - type: execution
        command: "yarn check --integrity"
```

### any

At least one check must pass:

```yaml
steps:
  deps:
    command: "yarn install"
    check:
      type: any
      checks:
        - type: presence
          target: "node_modules"
          kind: file
        - type: presence
          target: "vendor/bundle"
```

### Sub-checks with no verdict

A sub-check that cannot reach a verdict - a `change` check on a file that
does not exist, for example - is neither a pass nor a failure.

`all` still fails as soon as one sub-check definitely fails, but if none fail
and any were undecided, the combinator reports no verdict. `any` still passes
as soon as one sub-check passes, but if every branch was undecided it reports
no verdict rather than a failure. For a step's `check` or `checks`, Bivvy then
looks at the step's [recorded results](state.md#recorded-results).

## Forcing Re-run

Run one or more steps whatever their `check`, `satisfied_when`, and recorded
results say. Neither flag bypasses a precondition or
[`requires_passed`](steps.md#requiring-passed-steps-across-runs-requires_passed).

Force specific steps (comma-separated):

```bash
bivvy run --force deps,build
```

Force every step in the workflow:

```bash
bivvy run --force-all
```

Steps you force with these flags run without asking, even if they set
`confirm: true` or `sensitive: true`. To force a step on every run, set
[`force: true`](steps.md#always-re-run-a-step) on the step. It still asks when
the step sets `confirm` or `sensitive`.

## Named Checks

Any check can have a `name` field. Named checks can be referenced from `satisfied_when` conditions on the same step or on other steps:

```yaml
steps:
  install_deps:
    command: "yarn install"
    check:
      type: presence
      name: deps_installed
      target: "node_modules"
      kind: file
```

See [`satisfied_when`](#satisfied_when) below for how to reference named checks.

## `satisfied_when`

`satisfied_when` declares when a step's purpose is already fulfilled. It is a list of conditions that must **all** pass for the step to be considered satisfied. Unlike `check`, which reports whether the step's side effects already exist, `satisfied_when` lets you compose conditions from multiple sources, including checks defined on other steps.

When all conditions pass, the step is skipped, even if it has never run. When any condition fails or can't be decided, the step runs, even if the step's own `check` would have passed or an earlier run passed. In other words, `satisfied_when` decides alone.

### Choosing between `check` and `satisfied_when`

- Use `check` when one test, or a few tests on the same step, tell you the work is done.
- Use `satisfied_when` when the answer depends on checks from other steps, or when an earlier pass must never be enough on its own.

Write conditions that prove what you care about. A `node_modules` folder that exists may still hold old packages, so the examples below also check the packages.

### Inline conditions

Each condition can be an inline check definition (same syntax as `check`):

```yaml
steps:
  install_deps:
    command: "yarn install"
    satisfied_when:
      - type: presence
        target: "node_modules"
        kind: file
      - type: execution
        command: "yarn check --integrity"
```

### Referencing named checks

Use `ref` to reference a named check. Unqualified names refer to the same step; use `step_name.check_name` to reference a check on a different step:

```yaml
steps:
  install_deps:
    command: "yarn install"
    check:
      type: presence
      name: deps_present
      target: "node_modules"
      kind: file

  build:
    command: "yarn build"
    depends_on: [install_deps]
    satisfied_when:
      - ref: install_deps.deps_present
      - type: presence
        target: "dist"
        kind: file
      - type: change
        target: "."
```

In this example, the `build` step is skipped only when `install_deps`'s `deps_present` check passes, the `dist` folder exists, **and** nothing the step uses has changed since it last ran here. It assumes that `.gitignore` ignores `dist`. See [Watch all of a step's inputs](#watch-all-of-a-steps-inputs).

The other step must come earlier in the same run. If it is left out, for example with `--only` or `--step`, the condition fails and the step runs.

### Mixing refs and inline checks

You can freely mix `ref` entries and inline check definitions in the same `satisfied_when` list:

```yaml
satisfied_when:
  - ref: deps_installed                     # same-step named check
  - ref: install_deps.deps_present          # cross-step named check
  - type: execution                         # inline check
    command: "yarn check --integrity"
```

### How satisfaction is evaluated

Bivvy looks at these in order and stops at the first one that decides:

1. **`satisfied_when`** - if the step has any conditions here, they decide alone. The step is skipped only when all of them pass.
2. **`check` or `checks`** - if the check passes, the step is skipped. If it fails, the step runs. If it has no verdict, Bivvy goes on to the next point.
3. **[Recorded results](state.md#recorded-results)** - if the step already passed with the same inputs, it is skipped. Otherwise it runs.

Two things follow from this order:

- A passing check skips the step even if you changed its `input_files`. To notice those changes, add a `change` check with the target `.`.
- A failing check always makes the step run. An earlier pass can't overrule it.

One exception: when a later step in the run lists this step in
[`requires_passed`](steps.md#requiring-passed-steps-across-runs-requires_passed),
a passing check is not enough. The step must also have a recorded pass, so it
runs once if it has none.

A setting such as [`rerun_window`](../guides/auto-run.md#rerun_window) can ask
for a step to run again, but it never makes a step count as done.

Bivvy checks the step's dependencies and its `precondition` before any of this.
A failing precondition blocks the step, even if its `check` passes. See
[Preconditions](steps.md#preconditions).

## Behavior Options

```yaml
steps:
  deps:
    command: "yarn install"
    check:
      type: presence
      target: "node_modules"
      kind: file
    prompt_on_rerun: false     # Don't ask before skipping after a recent pass (default: false)
    skippable: true            # Allow skipping (default: true)
```
