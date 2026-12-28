# State Management

Bivvy remembers how each step ended, so it can skip work that is already done and notice when files have changed.

## How State Works

When you run Bivvy, it:

1. Identifies your project using a hash of the path and git remote
2. Loads any existing state from `~/.bivvy/projects/{hash}/` (or `~/.bivvy/repos/{hash}/` in tree mode)
3. Skips each step whose work is already done
4. Records whether each step that runs passes or fails
5. Appends a structured event log of the run to `~/.bivvy/logs/`

## Project Identification

Projects are uniquely identified by combining:

- The absolute path to the project root
- The git remote URL (if available)

If you move or rename the project folder, or change its git remote, Bivvy treats it as a new project. Steps without a passing `check` then run again. The same happens if you delete the folder and create it again in the same place.

With [`mode: tree`](#share-results-between-worktrees), only the location of the repository's main folder matters. You can move the other worktrees and keep their results.

## Recorded Results

Each time a step runs, Bivvy records whether it passed or failed, together with the step's inputs. Inputs are everything Bivvy compares to decide whether an earlier result still counts:

- The files that affect the step. These are all your project files, unless you list [`input_files`](steps.md#input-files-input_files).
- The step's command and its `before` and `after` commands, with their variables filled in.
- The environment variables your config sets for the step, including those from an `env_file`.
- The names of the tools the step requires.
- Your operating system and processor type.
- Anything you add with [`result_key`](steps.md#result-key-inputs-result_key) or [`settings.state.key`](settings.md#state-and-recorded-results).

This works the same way in every project, whether or not you list `input_files` or share results between worktrees.

### When a step is skipped because it passed before

If a step has no `check` or `satisfied_when`, or its `check` can't decide, Bivvy looks for a recorded result. It skips the step when all of these are true:

- The newest result for the current inputs is a pass. A newer failure cancels an older pass.
- The step's last run in this folder was not interrupted or cancelled, and its inputs did not change while it ran.
- If the `check` names something that must exist, that thing is there, and the step's last run in this folder passed with the same inputs.
- The step has run in this folder. With [`mode: tree`](#share-results-between-worktrees), a pass from another folder is enough, unless the `check` names something that must exist.

A pass does not expire. If you change a file and then change it back, the earlier pass counts again.

A passing `check` also skips a step, but it is not recorded as a pass. See [How Bivvy decides whether to skip a step](completed-checks.md#how-satisfaction-is-evaluated).

### When a result is not recorded as a pass

If a step changes its own input files, such as a formatter that rewrites your code, the first run does not count as a pass. The next run does, if it changes nothing.

If a step writes a file that is different each time, such as a log or a time stamp, that step and others that count the file run every time. Add the file to `.gitignore`, or list only the files that matter in [`input_files`](steps.md#input-files-input_files). To find the file, run `bivvy run --verbose`. The `Reason:` line of the step that writes the file names it.

If Bivvy can't read an input file, it can't compare the step with earlier runs. The step runs each time until the file can be read.

If a step's command uses an answer to a question that you have not answered yet, Bivvy asks and runs the step. When nobody can be asked, Bivvy uses the question's default answer to compare.

### What counts as your files

- **In a git repository:** tracked files and new files that `.gitignore` does not ignore. Uncommitted changes count. Committing a file without changing it makes no difference.
- **Without a git repository:** every file in the project folder. If git is installed, Bivvy still follows your `.gitignore` files. If git is not installed, ignored files count too.

Bivvy's own run lock files and version control folders such as `.git` never count.

### What Bivvy can't see

Bivvy only compares the inputs above. It does not notice changes to a database, a remote server, or a variable that is set only in your shell. To count these, add them with [`result_key`](steps.md#result-key-inputs-result_key), or give the step a [`check`](completed-checks.md).

If you edit a file while Bivvy is skipping several steps in a row, it may notice the edit only on the next run.

## Share Results Between Worktrees

A worktree is an extra checkout of the same repository in another folder. By default, each folder keeps its own results. To let every worktree of a repository use the same results, set `settings.state.mode` to `tree`:

```yaml
settings:
  state:
    mode: tree

steps:
  lint:
    command: "cargo clippy"
    input_files:
      - "src/**"
      - "Cargo.toml"
      - "Cargo.lock"
```

When `lint` passes in one worktree, Bivvy skips it in every other worktree where its inputs are the same.

- **Steps that create files:** a pass from another worktree does not create the files here. Give such a step a `check` for the files it creates. See [Skip a build that is up to date](completed-checks.md#skip-a-build-that-is-up-to-date).
- **Commands with a full path:** if a command contains a value that differs in each worktree, such as the full path of the folder, each worktree needs its own pass.
- **Change checks:** each worktree keeps its own record of the files a [change check](completed-checks.md#change) watches.

The first time you run in tree mode, Bivvy copies the step state and saved preferences of the worktree you run in. The original files are kept.

## Results From Earlier Versions

Bivvy 1.12.0 and earlier did not record enough to compare a step's inputs. Bivvy does not use those results, so after you upgrade, a step without a passing `check` runs once to record a new one.

Earlier versions also skipped a step for 4 hours after it passed, even if your files changed, unless you used `mode: tree`. Now a changed file makes the step run again, and a pass does not expire. See [Upgrade From 1.12.0](../guides/upgrade-from-1-12.md).

Older and newer versions don't see each other's results. If your team shares a machine or you switch between versions, each version records its own.

## Step State

Bivvy tracks the following for each step:

| Field | Description |
|-------|-------------|
| `last_run` | When the step last executed |
| `status` | Success, Failed, Skipped, or NeverRun |
| `duration_ms` | How long execution took |

### Step Status Values

- **Success** - Step completed without errors
- **Failed** - Step exited with non-zero code or error
- **Skipped** - Step was skipped (already complete or user choice)
- **NeverRun** - Step has never been executed

## Run History

Bivvy keeps a log of each run in `~/.bivvy/logs/`. The `bivvy last` and
`bivvy history` commands read these logs.

### Run Status Values

- **Success** - All steps completed successfully
- **Failed** - One or more steps failed
- **Aborted** - Execution was cancelled (Ctrl+C) or interrupted

## Change Detection

Use a `change` check to run a step again when a certain file changes:

```yaml
steps:
  dependencies:
    command: bundle install
    checks:
      - type: change
        target: Gemfile
        on_change: proceed
      - type: change
        target: Gemfile.lock
        on_change: proceed
```

Each check compares the file with what it contained when the step last succeeded. If the file changed, the step runs. If you edit a file while the step is running, the edit counts as a change on the next run.

See [Change checks](completed-checks.md#change) for deleted files, folders, and files that can't be read.

> Still using the legacy `watches:` field? See the [Migrate to the New Check Schema](../guides/migrate-to-checks.md) guide to convert it (along with `completed_check:` and `prompt_if_complete:`) to the modern check fields.

## Preferences

User choices are saved in `preferences.yml`:

```yaml
prompts:
  db_name: myapp_development
  install_mode: frozen

skip_behavior:
  seeds: skip_only

template_sources:
  rails: builtin
```

### Saved Preferences

| Type | Purpose |
|------|---------|
| `prompts` | Answers to interactive prompts |
| `skip_behavior` | How to handle skipped steps |
| `template_sources` | Which template source to use on collision |

## State File Locations

| File | Location |
|------|----------|
| Per-step state | `~/.bivvy/projects/{hash}/state.yml` |
| Preferences | `~/.bivvy/projects/{hash}/preferences.yml` |
| Project Index | `~/.bivvy/projects/index.yml` |
| Run event logs | `~/.bivvy/logs/*.jsonl` |
| Change-detection snapshots | `~/.bivvy/projects/{hash}/snapshots/` |
| Per-step state (tree mode) | `~/.bivvy/repos/{hash}/state.yml` |
| Preferences (tree mode) | `~/.bivvy/repos/{hash}/preferences.yml` |
| Recorded results | `~/.bivvy/projects/{hash}/step-results.json` |
| Recorded results (tree mode) | `~/.bivvy/repos/{hash}/step-results.json` |

## Log Retention and Pruning

Bivvy automatically manages log file size - there is **no manual
prune command**. Two settings under top-level `settings:` control
how aggressively old logs are deleted:

```yaml
settings:
  log_retention_days: 30   # Max age of log files in days (default: 30)
  log_retention_mb: 500    # Max total size of log files in MB (default: 500)
```

Files older than `log_retention_days` are deleted on each run.
When the on-disk total exceeds `log_retention_mb`, the oldest files
are deleted first until the cap is satisfied.

Step-level state retention (the count of stored runs) is governed
by `settings.history_retention` (default: 50).

## Querying State

### Last Run

```bash
bivvy last
```

Shows details of the most recent run including duration, status, and which steps executed.

### Full History

```bash
bivvy history
```

Shows a table of recent runs with timestamps and outcomes. Useful
filters and flags:

| Flag | Effect |
|---|---|
| `--limit N` | Show only the last N runs |
| `--since DURATION` | Show runs newer than `DURATION` (e.g., `7d`, `1h`) |
| `--detail` | Include per-run summary lines |
| `--json` | Emit machine-readable JSON |
| `--clear` | Delete this project's run logs (prompts unless `--force`) |

### Step History

A `--step` flag is accepted by `bivvy history` for forward
compatibility, but it is **not yet implemented** - the JSONL event
schema currently only stores per-step counts in the workflow summary,
not per-step records. When you pass `--step`, the command prints a
note and proceeds as if the flag were absent. Per-step history will
be added in a future release.

## Clearing State

To delete this project's run logs:

```bash
bivvy history --clear
```

To run without using any recorded result:

```bash
bivvy run --fresh
```

`--fresh` still uses each step's `check` and `satisfied_when`. If they pass, the step is still skipped. Every other step runs and records its new result. `requires_passed` still applies.

To run every step, whatever its checks say:

```bash
bivvy run --force-all
```

To force only specific steps to re-run regardless of their checks:

```bash
bivvy run --force dependencies,build
```

See [Forcing Re-run](completed-checks.md#forcing-re-run) for the full
set of force directives.
