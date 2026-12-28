---
title: CI Integration
description: Integrating Bivvy lint with CI/CD pipelines
---

# CI Integration

Bivvy's lint command supports SARIF output format, which is widely supported
by CI/CD systems and IDEs for displaying static analysis results.

## GitHub Actions

Upload SARIF results to GitHub Code Scanning:

```yaml
- name: Lint Bivvy config
  run: bivvy lint --format=sarif > bivvy.sarif

- uses: github/codeql-action/upload-sarif@v2
  with:
    sarif_file: bivvy.sarif
```

## GitLab CI

Export lint results as a report artifact:

```yaml
lint:
  script:
    - bivvy lint --format=json > bivvy-lint.json
  artifacts:
    reports:
      codequality: bivvy-lint.json
```

## VS Code

Use the [SARIF Viewer extension](https://marketplace.visualstudio.com/items?itemName=MS-SarifVSCode.sarif-viewer)
to view lint results directly in your editor:

1. Install the SARIF Viewer extension
2. Run `bivvy lint --format=sarif > .bivvy/lint.sarif`
3. Open the SARIF file to see issues in the editor

## Auto-fixing simple lint issues

`bivvy lint --fix` rewrites the file in place to correct issues that have a
mechanical fix (renaming deprecated keys, normalizing fields, and similar).
Bigger structural problems still need manual review.

In a workflow that just lints the configuration, you can fail the job if
the file would have been changed:

```yaml
- name: Bivvy lint (no auto-fix in CI)
  run: bivvy lint --strict
```

If you'd rather have CI open a pull request with the fixes, run
`bivvy lint --fix` and let your usual "create-pr-on-diff" tooling handle the
rest:

```yaml
- name: Apply Bivvy lint auto-fixes
  run: bivvy lint --fix

- name: Open PR if anything changed
  uses: peter-evans/create-pull-request@v6
  with:
    title: "chore: apply bivvy lint --fix"
```

`--fix` is only safe to run on a clean working tree -- run it before tests,
not after, so any rewrites are obvious in the diff.

## Running Bivvy in CI

Beyond linting, you can run Bivvy itself in CI to set up your test
environment. Bivvy auto-detects CI environments (via `CI`, `GITHUB_ACTIONS`,
and other common variables) and automatically forces non-interactive mode:

```yaml
# GitHub Actions
- name: Setup environment
  run: bivvy run --env ci
```

In CI mode, the workflow progress bar is suppressed to avoid noisy output
in log-based environments. If you ever need to force this behavior outside
auto-detected CI, pass `--non-interactive`. (An older `--ci` flag exists
for backwards compatibility but is deprecated and hidden -- prefer
`--non-interactive --env ci`.)

To read the results in a script, ask for a JSON report on stdout:

```yaml
- name: Setup environment
  run: bivvy run --env ci --json > bivvy-run.json
```

See [JSON Output](../commands/run.md#json-output) for the fields in the report.

### Which steps run in CI

A fresh CI machine has no [recorded results](../configuration/state.md#recorded-results).
Every step runs unless its own `check` or `satisfied_when` passes.

If your CI machine keeps the home folder between jobs, Bivvy also skips steps
that already passed with the same inputs. To run them again anyway, ignore
recorded results:

```yaml
- name: Setup environment
  run: bivvy run --env ci --fresh
```

On such a machine, a step with
[`prompt_on_rerun: true`](auto-run.md#prompt_on_rerun) that succeeded recently
does not run again, even if its inputs changed. `--fresh` runs it. This does not
apply with `settings.state.mode: tree`.

### If git reports "dubious ownership"

In some containers, the project folder belongs to another user, and git refuses
to read it. Bivvy then can't compare a step with earlier runs, so the step runs
each time and does not count for `requires_passed`.

Tell git to trust the folder before you run Bivvy:

```yaml
- name: Trust the project folder
  run: git config --global --add safe.directory "$PWD"
```

Bivvy does not see this setting if you pass it through the `GIT_CONFIG_COUNT`
environment variables.

### Remote configs and scripts

If your config uses `extends:`, `scripts:`, or `template_sources:` URLs, CI
cannot answer the question that approves a new URL, so the command stops with
exit code `2`. Add `--trust` to approve the URLs without asking:

```yaml
- name: Setup environment
  run: bivvy run --env ci --trust
```

Other commands that download these URLs need `--trust` in CI too, such as
`bivvy status`, `bivvy lint`, `bivvy templates`, and `bivvy add`. This
step checks your config and approves its template sources:

```yaml
- name: Lint Bivvy config
  run: bivvy lint --trust
```

See [Approve remote URLs](../configuration/index.md#approve-remote-urls) for
how approval works. For a private repository, set the token variable named
in `token_env` from your CI system's secret store. See
[Sign in to a private GitHub repository](../configuration/index.md#sign-in-to-a-private-github-repository).

### Missing tools

Bivvy installs nothing in CI, because nobody can answer the install question.
If a step needs a tool that is missing, Bivvy blocks that step and the steps
that depend on it. All other steps still run, and the run exits with code `6`.

- Install the tools your steps need before you run Bivvy.
- Start services, such as a database, before you run Bivvy.
- You don't need to activate a version manager. If the tool is installed, Bivvy
  finds it and uses it for the rest of the run.
- Set the inputs of [version-bump templates](../templates/builtin.md#version-bump-templates)
  in the config. Nobody can answer their question in CI.
- Variables such as `INSTALL_NODE=yes` have no effect in CI.

The message of each blocked step says what is missing. See
[What the messages mean](../configuration/requirements.md#what-the-messages-mean).
With `--json`, such a step has `block_reason: "requirement_not_met"`.

### Provided requirements

If Bivvy can't see a service or tool that you know is there, list it under
`provided_requirements`. Bivvy then does not look for it:

```yaml
# .bivvy/config.yml
settings:
  environments:
    ci:
      provided_requirements:
        - postgres-server
        - redis-server
        - docker
```

If something on this list is missing after all, the step runs and its command
fails.

### Environment-specific workflows

You can also set a `default_workflow` for CI to run a different set of
steps:

```yaml
settings:
  environments:
    ci:
      default_workflow: ci
      provided_requirements:
        - postgres-server

workflows:
  ci:
    description: "CI setup (no prompts)"
    steps: [deps, database, migrations]
    settings:
      non_interactive: true
```

See [Environments](../configuration/environments.md) for the full
environment configuration reference.

## Exit Codes

The lint command returns:
- `0` - No errors (warnings allowed)
- `1` - One or more errors found
- `2` - Configuration loading error

Use `--strict` to treat warnings as errors.

For `bivvy run`, exit code `1` means a step failed, `6` means a step was
blocked (for example, a step in `requires_passed` has not passed, or a
tool is missing), and `130`
means the run was interrupted or cancelled. See
[Exit Codes](../commands/run.md#exit-codes) for the full list.
