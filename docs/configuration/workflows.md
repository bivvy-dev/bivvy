# Workflows

Workflows define which steps run and in what order.

## Defining Workflows

```yaml
workflows:
  default:
    description: "Standard project setup"
    steps: [deps, db, assets]

  ci:
    steps: [deps, test, lint]

  reset:
    steps: [db_drop, db_create, db_migrate, db_seed]
```

`description` is optional and shown in `bivvy list` to help teammates
pick the right workflow.

## Running Workflows

```bash
bivvy
```

```bash
bivvy run -w ci
```

```bash
bivvy run -w reset
```

## Including Other Workflows

A workflow can include other workflows by name using `{ workflow: <name> }`
entries in its `steps:` list. The included workflow remains runnable on its
own, while the outer workflow composes its steps into a single run:

```yaml
workflows:
  rust-tests:
    description: "Run tests across all crates"
    steps:
      - test-core
      - test-cli

  commit-gate:
    description: "Pre-commit verification"
    steps:
      - fmt
      - workflow: rust-tests
      - lint
```

You can also use inline flow syntax (`steps: [fmt, { workflow: rust-tests }, lint]`)
and nest inclusions to arbitrary depth (an included workflow can include
other workflows).

### How Included Steps Run

- **One combined run**: Steps from included workflows run as part of the
  outer workflow. A step can use `depends_on` to wait for a step in an
  included workflow, and the reverse also works. Completed checks,
  preconditions, `--skip`, `--only`, `only_environments`, and
  `settings.parallel` / `settings.max_parallel` apply to every step in the
  combined run.
- **Each step runs once**: If two included workflows both list the same step,
  or you list it directly and through an include, it runs once, at the first
  place it appears. That place decides which workflows' settings and overrides
  apply to it.
- **Validation**: A workflow that includes itself, directly or through other
  workflows, and a workflow that includes a name that does not exist are
  config errors. `bivvy lint` reports them as
  [`workflow-cycle`](../reference/lint-rules.md#workflow-cycle) and
  [`unknown-included-workflow`](../reference/lint-rules.md#unknown-included-workflow).
  If you run such a workflow, Bivvy stops with
  `Circular workflow inclusion detected: a -> b -> a` or
  `Workflow 'commit-gate' includes unknown workflow 'rust-tests'`, and exits
  with code `2`.

### Which Settings Reach Included Steps

A workflow's settings apply to the steps it lists itself. An included workflow
keeps its own settings, so its steps run the same way when it is included as when
you run it alone.

| Setting in the outer workflow | Reaches included steps? |
|---|---|
| `env` and `env_file` | No |
| `settings.non_interactive` | No |
| `settings.after_always` | No |
| `auto_run_steps` | No |
| `force_all` | No |
| `overrides` | Yes, for the steps you name |
| `force` | Yes, for the steps you name |

If the included workflow does not set one of the first five, your project
defaults apply, not the outer workflow's value. Command-line flags such as
`--force-all` and `--non-interactive` apply to every step in the run.

### Change an Included Step

Name the step in the outer workflow's `overrides` or `force`:

```yaml
workflows:
  rust-tests:
    steps: [test-core, test-cli]

  commit-gate:
    steps:
      - fmt
      - workflow: rust-tests
    env:
      LOG_LEVEL: warn          # applies to fmt only
    overrides:
      test-core:
        env:
          LOG_LEVEL: warn      # applies to test-core too
        non_interactive: true
        after_always: true
    force: [test-cli]
```

If several workflows in a chain override the same field of a step, the outermost
workflow wins. For `env`, this is decided for each variable on its own.

### Portable Workflow Files and Inclusion

If an outer workflow (defined in `.bivvy/config.yml` or
`.bivvy/workflows/<outer>.yml`) includes a workflow defined in
`.bivvy/workflows/<inner>.yml`, Bivvy also loads the files of every workflow it
includes, and of the workflows those include, along with their bundled
`steps:` and `vars:`. Outer
workflow files take precedence over included workflow files if both bundle a
step or variable with the same name. Unrelated workflow files in
`.bivvy/workflows/` are still not parsed.

## Step Dependencies

Use `depends_on` to ensure steps run in order:

```yaml
steps:
  tools:
    template: mise-tools

  deps:
    template: yarn-install
    depends_on: [tools]

  db:
    template: postgres-install
    depends_on: [tools]

  assets:
    command: "yarn build"
    depends_on: [deps]

workflows:
  default:
    steps: [tools, deps, db, assets]
```

Bivvy resolves dependencies automatically. Steps without dependencies
between each other can run concurrently when parallel execution is
enabled. See
[Parallel Execution](settings.md#parallel-execution).

## Before/After Hooks

Run commands before or after a step:

```yaml
steps:
  db_migrate:
    command: "rails db:migrate"
    before:
      - "echo 'Starting migration...'"
    after:
      - "rails db:seed"
```

## Skipping Steps

Skip steps from the command line:

```bash
bivvy --skip deps
```

```bash
bivvy --only db,assets
```

### Skip Behavior

When you skip a step with `--skip`, Bivvy needs to decide what to do
with steps that depend on it. The `--skip-behavior` flag controls
this:

```bash
bivvy run --skip deps --skip-behavior skip_with_dependents
```

| Value | Effect |
|---|---|
| `skip_with_dependents` | Skip the listed step **and** every step that depends on it (default) |
| `skip_only` | Skip only the listed step; let dependents try to run |
| `run_anyway` | Skip nothing. The listed step runs too. |

This option is **CLI-only**. It is not configured in YAML.

## Workflow Environment Variables

A workflow can declare environment variables for the steps it lists. They do
not reach the steps of [included workflows](#which-settings-reach-included-steps):

```yaml
workflows:
  ci:
    steps: [deps, test]
    env:
      CI: "true"
      RAILS_ENV: test
    env_file: .env.ci
```

`env_file` is loaded relative to the project root. Values in `env:`
win over `env_file`. Workflow-level values override
`settings.env:` / `settings.env_file:` from the project-wide settings,
and step-level `env:` / `env_file:` override workflow-level values. To change a
variable that a step sets itself, use [`overrides`](#per-step-overrides).
Shell-exported variables (`FOO=bar bivvy run`) win over all of them.
See [Environment Variable Precedence](steps.md#environment-variable-precedence).

## Workflow Settings

Configure defaults for the steps a workflow lists with the `settings:` block:

```yaml
workflows:
  ci:
    steps: [deps, test]
    settings:
      non_interactive: true
      after_always: true
```

- `non_interactive: true` runs these steps as `bivvy run --non-interactive` does - no prompts, all interactive choices use their defaults.
- `after_always: true` sets the default for steps in this workflow to run their `after` commands even when a step fails, stops in a `before` hook, or is cancelled. Individual steps can still set `after_always` to override this default.

These settings do not reach the steps of [included workflows](#which-settings-reach-included-steps).

## Workflow-Level Auto-Run

Override the auto-run setting for every step a workflow lists with
`auto_run_steps`. Individual step overrides still take precedence. Steps of
[included workflows](#which-settings-reach-included-steps) are not affected:

```yaml
workflows:
  release:
    description: "Cut a release"
    steps: [build, test, tag, publish]
    auto_run_steps: false   # prompt before each step in this workflow
```

`auto_run_steps: true` runs each of these steps without asking first;
`auto_run_steps: false` prompts before each one. See
[Auto-Run and the Decision Engine](../guides/auto-run.md).

## Per-Step Overrides

A workflow can change some settings of individual steps without redefining
the step itself. Use the `overrides:` map, keyed by step name. You can also
name steps of [included workflows](#change-an-included-step):

```yaml
workflows:
  release:
    steps: [build, test, publish]
    overrides:
      publish:
        auto_run: false        # always prompt before publish in this workflow
        prompt_on_rerun: true
        rerun_window: "0"      # an earlier pass is never enough
        env:
          TARGET: production
```

Supported override fields:

| Field | Description |
|---|---|
| `auto_run` | Override the step's auto-run flag for this workflow |
| `prompt_on_rerun` | Override whether re-runs prompt |
| `rerun_window` | Override how old a pass may be before the step runs again |
| `run_lock` | Override whether the step takes the worktree lock, so only one locked step runs at a time |
| `after_always` | Override whether the step runs `after` hooks on failure or cancellation |
| `timeout` | Override the step's wall-clock time limit (`0`, `"none"`, or `"off"` turns it off) |
| `no_output_timeout` | Override how long the step may go without output (`0`, `"none"`, or `"off"` turns it off) |
| `slot_weight` | Override how many machine-wide run slots the step uses |
| `input_files` | Override the files that affect the step's recorded result (alias `input_globs`) |
| `result_key` | Replace the step's `result_key` |
| `requires_passed` | Replace the list of steps that must have passed first. `[]` removes it for this workflow. |
| `reuse_recorded_result` | Override whether a recorded pass is reused |
| `env` | Set environment variables. They replace the step's own `env` and `env_file` values. A variable set in your shell still wins. |
| `non_interactive` | Override whether the step runs without asking anything |

## Forcing Steps in a Workflow

Workflows can opt specific steps, or every step, out of check
evaluation, the same way `--force` and `--force-all` do on the CLI.
Useful when a workflow exists specifically to refresh state (a
`fresh-start` workflow that always reinstalls, a `migrate` workflow
that should never be skipped, etc.).

Force specific steps every time the workflow runs:

```yaml
workflows:
  partial-refresh:
    steps: [install, build, migrate]
    force: [migrate]
```

Force every step the workflow lists. Steps of
[included workflows](#which-settings-reach-included-steps) are not forced, unless
you name them in `force`:

```yaml
workflows:
  fresh-start:
    steps: [install, build, migrate]
    force_all: true
```

Workflow-level directives add to CLI flags and step-level
`force: true`. Any of them can force a step, and none of them can turn
force off. None of them bypasses a precondition or
[`requires_passed`](steps.md#requiring-passed-steps-across-runs-requires_passed).
Steps forced by a workflow or a CLI flag run without asking. A step with its own
`force: true` still asks if it sets `confirm` or `sensitive`. See
[Forcing Re-run](completed-checks.md#forcing-re-run).

## Portable Workflow Files

A file at `.bivvy/workflows/<name>.yml` can carry its own step
definitions and variables alongside the workflow declaration. Drop
one of these into a project and `bivvy run -w <name>` works end-to-end, with
no need to split steps across multiple files.

```yaml
# .bivvy/workflows/release-prepare.yml
description: "Prepare a release branch"

vars:
  current_version:
    command: "bin/rails runner 'puts MyApp::VERSION'"

steps:
  fetch-working:
    title: "Fetch working branch"
    command: "git fetch origin ${working_branch}"

  finalize-changelog:
    title: "Finalize changelog"
    command: "bundle exec rake reissue:finalize"
    depends_on: [fetch-working]

workflow:
  steps:
    - fetch-working
    - finalize-changelog
  env_file: .bivvy/release.env
```

The `workflow:` block is the workflow declaration itself (ordering,
env, force directives), with exactly the same shape as inline workflows
under `workflows:` in `.bivvy/config.yml`. The file's top-level
`steps:` and `vars:` blocks are bundled with this workflow but can be
overridden by the project file or `.bivvy/config.local.yml`.

### Resolution Order

When `bivvy run -w <name>` executes, configuration merges in this order
(later overrides earlier):

1. Remote `extends:` URLs
2. `~/.bivvy/config.yml`
3. `.bivvy/config.yml`
4. `.bivvy/steps/*.yml`
5. `.bivvy/workflows/<the-named-one>.yml`
6. `.bivvy/config.local.yml`

Only the workflow file matching the requested name participates.
Sibling workflow files are not parsed, so a malformed neighbor cannot
break a run of an unrelated workflow.

### Legacy Workflow Files

Files written in the legacy shape (`description` + `steps:` as an
ordered list of names, no `workflow:` block) continue to work
unchanged. The new format is detected by the presence of a top-level
`workflow:` mapping.
