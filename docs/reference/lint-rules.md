---
title: Lint Rules Reference
description: Complete reference for Bivvy's configuration validation rules
---

# Lint Rules Reference

Bivvy includes built-in lint rules to validate your configuration.
Run `bivvy lint` to check your configuration for issues.

## Severity Levels

| Level | Description |
|-------|-------------|
| Error | Prevents execution, must be fixed |
| Warning | Should be addressed, but won't block |
| Hint | Informational suggestion |

## Output Formats

The lint command supports multiple output formats:

Human-readable (default):

```bash
bivvy lint
```

JSON output:

```bash
bivvy lint --format=json
```

SARIF output (for IDE/CI integration):

```bash
bivvy lint --format=sarif
```

## Auto-Fix

Some rules support automatic fixes:

```bash
bivvy lint --fix
```

## Strict Mode

Treat warnings as errors:

```bash
bivvy lint --strict
```

## Built-in Rules

### app-name-format

**Severity:** Warning (Error if empty)
**Auto-fix:** Yes

Validates the `app_name` field follows naming conventions.

**Checks:**
- `app_name` is not empty (Error)
- `app_name` does not contain spaces (Warning)

**Example - Invalid:**
```yaml
app_name: "My App Name"  # Warning: contains spaces
```

**Example - Valid:**
```yaml
app_name: my-app-name
```

**Suggestion:** When spaces are detected, suggests kebab-case alternative.

---

### required-fields

**Severity:** Error
**Auto-fix:** No

Ensures required configuration fields are present.

**Checks:**
- `app_name` field must be present (Error)
- At least one workflow should be defined (Warning)

**Example - Invalid:**
```yaml
# Missing app_name
steps:
  hello:
    command: echo hello
```

**Example - Valid:**
```yaml
app_name: my-app
steps:
  hello:
    command: echo hello
workflows:
  default:
    steps: [hello]
```

---

### circular-dependency

**Severity:** Error
**Auto-fix:** No

Detects circular dependencies between steps in the `depends_on` field.

**Checks:**
- No step can be part of a dependency cycle

**Example - Invalid:**
```yaml
steps:
  a:
    command: echo a
    depends_on: [b]
  b:
    command: echo b
    depends_on: [c]
  c:
    command: echo c
    depends_on: [a]  # Creates cycle: a -> b -> c -> a
```

**Example - Valid:**
```yaml
steps:
  a:
    command: echo a
    depends_on: [b]
  b:
    command: echo b
    depends_on: [c]
  c:
    command: echo c
```

**Diagnostic:** Reports the full cycle path (e.g., "a -> b -> c -> a").

---

### self-dependency

**Severity:** Error
**Auto-fix:** No

Detects steps that depend on themselves.

**Checks:**
- A step cannot list itself in `depends_on`

**Example - Invalid:**
```yaml
steps:
  build:
    command: make build
    depends_on: [build]  # Error: self-dependency
```

**Example - Valid:**
```yaml
steps:
  build:
    command: make build
    depends_on: [setup]
```

---

### undefined-dependency

**Severity:** Error
**Auto-fix:** No

Ensures all `depends_on` references point to existing steps.

**Checks:**
- Every step name in `depends_on` must exist in `steps`

**Example - Invalid:**
```yaml
steps:
  build:
    command: make build
    depends_on: [nonexistent]  # Error: step doesn't exist
```

**Example - Valid:**
```yaml
steps:
  setup:
    command: npm install
  build:
    command: npm run build
    depends_on: [setup]
```

---

### undefined-workflow-force

**Severity:** Error
**Auto-fix:** No

Ensures every step name in a workflow's `force:` list refers to a defined step.

**Checks:**
- Each entry in `workflows.<name>.force` must exist in `steps`

**Example - Invalid:**
```yaml
steps:
  build:
    command: cargo build
workflows:
  release:
    steps: [build]
    force: [nonexistent]  # Error: step doesn't exist
```

**Example - Valid:**
```yaml
steps:
  build:
    command: cargo build
workflows:
  release:
    steps: [build]
    force: [build]
```

**Diagnostic:** Reports the workflow name and the undefined step (e.g., "Workflow 'release' force list references undefined step 'nonexistent'").

---

### undefined-template

**Severity:** Error
**Auto-fix:** No

Validates that template references resolve to actual templates.

**Checks:**
- Template names in `template` field must exist in the registry

**Example - Invalid:**
```yaml
steps:
  deps:
    template: nonexistent-template  # Error: template not found
```

**Example - Valid:**
```yaml
steps:
  deps:
    template: brew  # Built-in template
    inputs:
      packages: [git, node]
```

---

### template-inputs

**Severity:** Error/Warning
**Auto-fix:** No

Validates that template inputs match their contracts.

**Checks:**
- Required inputs without defaults must be provided, unless the template asks for them (Error)
- Input types must match the template (Error)
- An input of type `path` must be a file or folder inside the project (Error)
- Unknown inputs produce a warning (Warning)

**Example - Invalid (missing required):**
```yaml
steps:
  deps:
    template: my-template
    # Missing required input 'packages'
```

**Example - Invalid (wrong type):**
```yaml
steps:
  deps:
    template: my-template
    inputs:
      enabled: "not a boolean"  # Error: expected boolean
```

**Example - Valid:**
```yaml
steps:
  deps:
    template: my-template
    inputs:
      packages: [git, node]
      enabled: true
```

---

### template-command-override

**Severity:** Warning
**Auto-fix:** No

A step replaces the `command` of its template but keeps the template's checks.
Those checks look for what the template's own command creates, so your step may
run every time or be skipped by mistake.

Set `checks` for your own command. If the message names `satisfied_when`, set that
instead. If the template's checks also fit your command, you can ignore the
warning.

**Example - Invalid:**
```yaml
steps:
  build:
    template: vite-build
    command: "yarn build"
```

**Example - Valid:**
```yaml
steps:
  build:
    template: vite-build
    command: "yarn build"
    checks:
      - type: presence
        target: build/index.html
      - type: change
        target: "."
    input_files:
      - "!build/**"
```

---

### unused-template-check

**Severity:** Warning
**Auto-fix:** No

A step sets `check` or `checks`, but its template has `satisfied_when`, which
decides alone. The step's check is never used.

**Example - Invalid:**
```yaml
steps:
  setup:
    template: laravel-setup
    check:
      type: presence
      target: .env
```

**Example - Valid:**
```yaml
steps:
  setup:
    template: laravel-setup
    satisfied_when: []
    check:
      type: presence
      target: .env
```

---

### presence-kind

**Severity:** Warning
**Auto-fix:** No

A `presence` check has a target without `/` or `.`, and no `kind`. Bivvy then looks
for a program with that name, not for a file or folder.

**Example - Invalid:**
```yaml
steps:
  deps:
    command: "npm install"
    check:
      type: presence
      target: node_modules
```

**Example - Valid:**
```yaml
steps:
  deps:
    command: "npm install"
    check:
      type: presence
      target: node_modules
      kind: file
```

---

### check-fields-exclusive

**Severity:** Error
**Auto-fix:** No

Ensures a step does not set both `check` (singular) and `checks` (list) at the
same time. Pick one form per step.

**Checks:**
- A step with `check` set must not also have a non-empty `checks` list

**Example - Invalid:**
```yaml
steps:
  build:
    command: cargo build
    check:
      type: presence
      target: target/debug/myapp
    checks:
      - type: execution
        command: cargo build --offline
```

**Example - Valid:**
```yaml
steps:
  build:
    command: cargo build
    checks:
      - type: presence
        target: target/debug/myapp
      - type: execution
        command: cargo build --offline
```

**Diagnostic:** "Step '<name>' has both 'check' and 'checks' fields. Use only one."

---

### deprecated-fields

**Severity:** Warning
**Auto-fix:** No

Detects deprecated YAML field names and `type:` values. Because old field
names have been removed from the typed schema, serde would silently ignore
them. This rule scans the raw YAML text so renamed fields do not become
silent no-ops.

**Detected fields:**

| Deprecated | Replacement |
|------------|-------------|
| `completed_check:` | `check:` or `checks:` |
| `type: marker` | Use a specific check type, or remove the check |
| `type: file_exists` | `type: presence` |
| `type: command_succeeds` | `type: execution` |
| `watches:` | `check: { type: change, target: ... }` |
| `prompt_if_complete:` | `prompt_on_rerun:` |
| `log_path:` (in output settings) | Removed. JSONL logs are written to `~/.bivvy/logs/` automatically |

**Example - Invalid:**
```yaml
steps:
  setup:
    command: bundle install
    completed_check:        # Warning: deprecated, use 'check' or 'checks'
      type: file_exists     # Warning: use 'type: presence' instead
      path: Gemfile.lock
    prompt_if_complete: true  # Warning: use 'prompt_on_rerun' instead
```

**Example - Valid:**
```yaml
steps:
  setup:
    command: bundle install
    check:
      type: presence
      target: Gemfile.lock
    prompt_on_rerun: true
```

**Diagnostic:** Each deprecated field is reported with its file, line number, and the suggested replacement.

---

### unknown-requirement

**Severity:** Warning
**Auto-fix:** No

Requirement name in a step's `requires` list is not in the built-in registry
or the config's `requirements` map.

**Checks:**
- Every name in `requires` must be a known requirement

**Example - Invalid:**
```yaml
steps:
  build:
    command: make build
    requires: [nonexistent-tool]  # Warning: unknown requirement
```

**Example - Valid:**
```yaml
steps:
  build:
    command: make build
    requires: [ruby, node]
```

---

### circular-requirement-dep

**Severity:** Error
**Auto-fix:** No

Circular dependency chain detected in requirement install dependencies.

**Example - Invalid:**
A requirement whose install template depends on itself through a chain.

---

### unknown-environment-in-step

**Severity:** Warning
**Auto-fix:** No

A step's `environments` override block references an environment name that
is not a built-in environment and not defined in `settings.environments`.

**Example - Invalid:**
```yaml
steps:
  build:
    command: make build
    environments:
      nonexistent:  # Warning: unknown environment
        command: make build-fast
```

---

### unknown-environment-in-only

**Severity:** Warning
**Auto-fix:** No

A step's `only_environments` list includes an environment name that is not
a built-in environment and not defined in `settings.environments`.

**Example - Invalid:**
```yaml
steps:
  build:
    command: make build
    only_environments: [nonexistent]  # Warning: unknown environment
```

---

### environment-default-workflow-missing

**Severity:** Error
**Auto-fix:** No

An environment's `default_workflow` references a workflow that doesn't exist
in the config.

---

### unreachable-environment-override

**Severity:** Warning
**Auto-fix:** No

A step has an environment override for an environment that is excluded by
its own `only_environments` list. The override can never take effect.

---

### custom-environment-shadows-builtin

**Severity:** Warning
**Auto-fix:** No

A custom environment name in `settings.environments` matches a built-in
environment name (`ci`, `docker`, `codespace`, `development`).

---

### redundant-environment-override

**Severity:** Hint
**Auto-fix:** No

An environment override specifies field values identical to the base step.

---

### redundant-env-null

**Severity:** Hint
**Auto-fix:** No

An environment override sets an env var to `null` (remove), but that var
is not present in the base step's `env` map.

---

### environment-circular-dependency

**Severity:** Error
**Auto-fix:** No

Circular dependency detected in per-environment `depends_on` overrides.

---

### install-template-missing

**Severity:** Hint
**Auto-fix:** No

A requirement has neither an `install_command` nor an `install_template`, so Bivvy
can't offer to install it. Requirements that check a service are not reported, because
Bivvy never installs those.

---

### unusable-install-template

**Severity:** Warning
**Auto-fix:** No

The `install_template` of a custom requirement can't install its tool.

**Checks:**
- The template exists (Warning)
- A built-in template installs the tool that the requirement checks (Warning)

Set `install_command` instead. A requirement with an `install_command` is not
reported. See [Let Bivvy install your tool](../configuration/requirements.md#let-bivvy-install-your-tool).

**Example - Invalid:**
```yaml
requirements:
  graphviz:
    check:
      type: command_succeeds
      command: "dot -V"
    install_template: brew-install
```

**Example - Valid:**
```yaml
requirements:
  graphviz:
    check:
      type: command_succeeds
      command: "dot -V"
    install_command: "brew install graphviz"
```

---

### unused-install-command

**Severity:** Warning
**Auto-fix:** No

A requirement that checks a service has an `install_command`. Bivvy never
installs services, so the command is never used. Add a second requirement that
checks for the program with `command_succeeds`, and move the `install_command`
there.

---

### service-requirement-without-hint

**Severity:** Warning
**Auto-fix:** No

A service requirement (e.g., `postgres-server`) lacks an `install_hint`,
making it hard for users to fix the gap manually.

---

### `workflow-shape-shorthand` (error)

What it catches: a workflow value written as a bare YAML sequence
instead of a mapping with a `steps:` key. Inspects raw YAML in
`.bivvy/config.yml` and `.bivvy/workflows/*.yml` so the diagnostic
points at the offending file and line.

Bad:
```yaml
workflows:
  default:
    - build
    - test
```

Good:
```yaml
workflows:
  default:
    steps:
      - build
      - test
```

---

### `workflow-singular-typo` (error)

What it catches: top-level key typos in the workflow files.
`.bivvy/config.yml` must use `workflows:` (plural). A workflow split
file under `.bivvy/workflows/` must use `workflow:` (singular). Either
typo would otherwise be silently ignored by serde defaults.

Bad (in `.bivvy/config.yml`):
```yaml
workflow:
  default:
    steps: [build]
```

Good (in `.bivvy/config.yml`):
```yaml
workflows:
  default:
    steps: [build]
```

---

### `workflow-references-template-not-step` (warning)

What it catches: a workflow's `steps:` list contains a name that
includes a `/`, strongly suggesting a template path was pasted in
place of a step alias. The suggestion shows the matching `bivvy add`
invocation that would register the template under an alias.

Bad:
```yaml
workflows:
  release:
    steps:
      - rust/version-bump
```

Good:
```yaml
steps:
  version-bump:
    template: rust/version-bump
workflows:
  release:
    steps:
      - version-bump
```

---

### `step-name-collision` (warning)

What it catches: the same step name is defined with diverging bodies
in multiple files (e.g., `.bivvy/config.yml` and
`.bivvy/steps/setup.yml`). Merging silently picks one definition and
the other becomes invisible. Walks up from the cwd to find the
project root; skips silently when no `.bivvy/` directory exists.

Bad (`.bivvy/config.yml`):
```yaml
steps:
  setup:
    command: cargo build
```
Bad (`.bivvy/steps/setup.yml`):
```yaml
steps:
  setup:
    command: cargo test
```

Good: define `setup` in exactly one file, or rename one of them.

---

### `unused-step` (hint)

What it catches: a step defined in `steps:` that no workflow uses. A
step counts as used when a workflow lists it in `steps:`, reaches it
through an included workflow (`- workflow: <name>`), reaches it through
`depends_on`, or names it in `force:` or `overrides:`. Skipped when no
workflows are defined.

Bad:
```yaml
steps:
  build:
    command: cargo build
  orphan:
    command: cargo install
workflows:
  default:
    steps: [build]
```

Good: reference `orphan` from a workflow or remove the step.

---

### `unused-template-source` (hint)

What it catches: a `template_sources:` entry whose name (last URL
path segment, sans `.git`) doesn't match the prefix of any step's
`template:` field. The heuristic is permissive, and the rule is
informational only.

Bad:
```yaml
template_sources:
  - url: https://github.com/acme/postgres-tpl.git
  - url: https://github.com/acme/redis-tpl.git
steps:
  install_pg:
    template: postgres-tpl/server
```

Good: also use `redis-tpl/<name>` from a step, or remove the
`redis-tpl` source.

---

### `dead-environment` (hint)

What it catches: an environment defined in `settings.environments`
that is never referenced by `settings.default_environment`, a step's
`only_environments`, or a step's `environments:` override. Built-in
names (`ci`, `docker`, `codespace`, `development`) are always live.

Bad:
```yaml
settings:
  environments:
    staging:
      provided_requirements: [postgres-server]
```

Good: reference `staging` from a step's `only_environments`, set
`settings.default_environment: staging`, or remove the entry.

---

### `interpolation-syntax-error` (error)

What it catches: malformed `${...}` interpolation in any
string-valued config field. Specifically reports:

- Unterminated `${...` (no closing brace)
- Empty references `${}`
- Dotted references in unknown namespaces (e.g. `${unknown.foo}`)
- Keys missing in known namespaces (`vars`, `secrets`, `scripts`, `prompts`)
- Flat references that don't resolve to any var, secret, prompt,
  built-in, or env-var-shaped name (uppercase + underscores)

`${scripts_dir}` is a built-in name. A `${scripts.<key>}` reference must
match a key under `scripts:`.

Bad:
```yaml
steps:
  greet:
    command: "echo ${typo_var}"
```

Good:
```yaml
vars:
  typo_var: hello
steps:
  greet:
    command: "echo ${typo_var}"
```

---

### `secret-without-handler` (warning)

What it catches: a step references `${secrets.<name>}` but the
secret's `command:` handler is empty (or whitespace-only). The
command field is the only resolution path, so an empty command means
the reference cannot resolve at runtime.

Bad:
```yaml
secrets:
  api_key:
    command: ""
steps:
  fetch:
    command: 'curl -H "Auth: ${secrets.api_key}"'
```

Good:
```yaml
secrets:
  api_key:
    command: op read api_key
```

---

### `local-config-overrides-secret` (hint)

What it catches: `.bivvy/config.local.yml` redefines a
`secrets.<name>.command:` previously declared in `.bivvy/config.yml`.
Local edits are gitignored, so a teammate auditing the committed
config wouldn't see the change. Surfacing it lets reviewers confirm
the override is intentional.

Bad (`.bivvy/config.yml`):
```yaml
secrets:
  api_key:
    command: op read api_key
```
Bad (`.bivvy/config.local.yml`):
```yaml
secrets:
  api_key:
    command: cat ~/.secrets/api_key
```

Good: keep the project handler aligned, or accept the local override
deliberately.

---

### timeout-format

**Severity:** Error
**Auto-fix:** No

Checks that every `timeout` and `no_output_timeout` value is a valid
time. This covers `settings.defaults`, steps, environment overrides, and
workflow overrides.

**Checks:**
- The value is whole seconds, or a number followed by `ms`, `s`, `m`, `h`, or `d`
- `0`, `none`, and `off` are accepted and turn the limit off

**Example - Invalid:**
```yaml
steps:
  test:
    command: cargo test
    timeout: "5mm"
```

**Example - Valid:**
```yaml
steps:
  test:
    command: cargo test
    timeout: "5m"
```

See [Timeouts and No-Output Watchdog](../configuration/steps.md#timeouts-and-no-output-watchdog).

---

### workflow-cycle

**Severity:** Error
**Auto-fix:** No

Detects circular inclusions between workflows (direct self-inclusion or
transitive cycles through `{ workflow: <name> }` entries).

**Example - Invalid:**
```yaml
workflows:
  a:
    steps:
      - workflow: b
  b:
    steps:
      - workflow: a
```

Diamond inclusions (where two workflows both include a shared workflow) are
valid and not flagged.

---

### unknown-included-workflow

**Severity:** Error
**Auto-fix:** No

Ensures every `{ workflow: <name> }` entry inside a workflow's `steps:` list
references a workflow defined in the configuration (inline in
`.bivvy/config.yml` or in `.bivvy/workflows/<name>.yml`).

**Example - Invalid:**
```yaml
workflows:
  commit-gate:
    steps:
      - workflow: rust-tests  # rust-tests is not defined
```

**Example - Valid:**
```yaml
workflows:
  rust-tests:
    steps: [test-core]
  commit-gate:
    steps:
      - workflow: rust-tests
```

---

### run-slots

**Severity:** Error
**Auto-fix:** No

Validates `settings.run_slots` fields before a run starts.

**Checks:**
- `budget` is at least `1` when set
- `wait_timeout` parses as a valid duration, `0`, or `none`
- `disk.min_free` parses as a valid byte size
- `load.max` is a positive finite number

`bivvy run` also refuses to start with these errors and exits with code `2`.
See [Machine-Wide Run Slots and Resource Checks](../configuration/settings.md#machine-wide-run-slots-and-resource-checks).

**Example - Invalid:**
```yaml
settings:
  run_slots:
    budget: 0
    wait_timeout: "5x"
    disk:
      min_free: "10XB"
    load:
      max: -1.0
```

**Example - Valid:**
```yaml
settings:
  run_slots:
    budget: 4
    wait_timeout: "5m"
    disk:
      min_free: "10GiB"
      action: refuse
    load:
      max: 8.0
      action: delay
```

---

### state-settings

**Severity:** Error, or Warning where noted
**Auto-fix:** No

Checks `settings.state`, `input_files`, `result_key`, and `reuse_recorded_result`, on steps, environment overrides, and workflow overrides.

**Checks:**
- `settings.state.max_entries` is at least `1` when set (Error)
- `settings.state.baseline_branch` is not empty (Error)
- Entries in `settings.state.key.env` and `settings.state.key.commands` are not empty (Error)
- Patterns in `input_files` are not empty and not a bare `!` (Error)
- Patterns in `input_files` that point outside the project folder have no wildcards (Error)
- Entries in `result_key.env` and `result_key.commands` are not empty (Error)
- `result_key` with `files: false` has at least one entry in `env` or `commands` (Error)
- `result_key` with `files: false` is not set beside `input_files`, which then have no effect (Warning)
- `settings.state.baseline_branch` is not set to a branch other than `main`. The setting does nothing anymore, so you can remove it. (Warning)
- `reuse_recorded_result: true` is not set where it does nothing. Bivvy already skips steps that passed with the same inputs, so you can remove it. (Warning)

`reuse_recorded_result: true` is not reported when a `false` elsewhere applies to
the same step, because `true` may be needed to override it.

All of these settings work the same with `mode: folder` and `mode: tree`. The rule
also checks what a step takes from its template.

`bivvy run` also refuses to start when any of the errors above are
present, and exits with code `2`.

See [State and Recorded Results](../configuration/settings.md#state-and-recorded-results)
and [Input Files](../configuration/steps.md#input-files-input_files).

**Example - Invalid:**
```yaml
settings:
  state:
    mode: tree
    max_entries: 0
steps:
  test:
    command: "cargo test"
    input_files:
      - "!"
      - "../shared/**"
```

**Example - Valid:**
```yaml
settings:
  state:
    mode: tree
steps:
  test:
    command: "cargo test"
    input_files:
      - "src/**"
      - "!src/generated/**"
      - "../shared/config.toml"
```

---

### requires-passed

**Severity:** Error
**Auto-fix:** No

Checks the `requires_passed` lists of steps, environment overrides, and workflow overrides.

**Checks:**
- Every name in `requires_passed` is non-empty and exists in `steps` (Error)
- A step does not list itself in `requires_passed` (Error)
- No steps need each other in a circle through `requires_passed` and `depends_on`, in any environment or workflow (Error)

`bivvy run` also refuses to start with these errors and exits with code `2`.
See [Requiring Passed Steps Across Runs](../configuration/steps.md#requiring-passed-steps-across-runs-requires_passed).

An object such as `{ steps: [lint], hard: false }` is reported as a
`parse-error` that shows the list to write.

**Example - Invalid:**
```yaml
steps:
  test:
    command: "cargo test"
    requires_passed: [missing-step, test]
```

**Example - Valid:**
```yaml
steps:
  lint:
    command: "cargo clippy"
  test:
    command: "cargo test"
    requires_passed: [lint]
```

---

### change-check-settings

**Severity:** Error
**Auto-fix:** No

Checks `change` checks with the target `.`, which compare [all of a step's inputs](../configuration/completed-checks.md#watch-all-of-a-steps-inputs) with its last run in this folder.

**Checks:**
- Such a check does not set `baseline`, `baseline_snapshot`, `baseline_git`, `scope`, or `size_limit` (Error)

`bivvy run` also refuses to start with these errors and exits with code `2`.

**Example - Invalid:**
```yaml
steps:
  build:
    command: "yarn build"
    check:
      type: change
      target: "."
      baseline_git: main
```

**Example - Valid:**
```yaml
steps:
  build:
    command: "yarn build"
    check:
      type: change
      target: "."
```

---

### invalid-script

**Severity:** Error
**Auto-fix:** No

Validates the keys and URLs under `scripts:`.

**Checks:**
- A script key is not empty (Error)
- A script key uses forward slashes and has no backslashes (Error)
- A script key does not start or end with `/` (Error)
- A script key does not use `.` or `..` as a folder name (Error)
- A script URL is not empty and starts with `http://` or `https://` (Error)
- A script URL does not point at a cloud metadata address, such as `169.254.169.254`, `100.100.100.200`, or `metadata.google.internal` (Error)

`bivvy run` also refuses to start when any of these errors are
present, before it downloads anything, and exits with code `2`.
See [`scripts:`](../configuration/index.md#scripts).

**Example - Invalid:**
```yaml
scripts:
  ../gate.sh:
    url: ftp://example.com/gate.sh
```

**Example - Valid:**
```yaml
scripts:
  gate/gate.sh:
    url: https://example.com/gate.sh
```

---

### invalid-extends-url

**Severity:** Error
**Auto-fix:** No

Validates the URLs under `extends:`.

**Checks:**
- An `extends:` URL is not empty (Error)
- An `extends:` URL starts with `http://` or `https://` (Error)
- An `extends:` URL does not point at a cloud metadata address, such as `169.254.169.254`, `100.100.100.200`, or `metadata.google.internal` (Error)

`bivvy run` also refuses to start when any of these errors are
present, before it downloads anything, and exits with code `2`.

URLs in your own config files can point at `localhost` and private network
addresses. When a downloaded config names one of these addresses, Bivvy
refuses it while loading, and `bivvy lint --all` and `bivvy run` stop with
exit code `2`. See
[Addresses Bivvy refuses](../configuration/index.md#addresses-bivvy-refuses).

**Example - Invalid:**
```yaml
extends:
  - url: http://169.254.169.254/latest/config.yml
```

**Example - Valid:**
```yaml
extends:
  - url: https://example.com/team-base.yml
```

---

### insecure-auth-url

**Severity:** Error
**Auto-fix:** No

Makes sure tokens are never sent over plain HTTP. Git sources ignore `auth:`, so this rule skips them.

**Checks:**
- A URL under `scripts:`, `extends:`, or an HTTP `template_sources:` entry that has an `auth:` block starts with `https://` (Error)

`bivvy run` also refuses to start when any of these errors are
present, before it downloads anything, and exits with code `2`.
See [Authentication](../templates/remote-sources.md#authentication).

**Example - Invalid:**
```yaml
extends:
  - url: http://example.com/team-base.yml
    auth:
      type: bearer
      token_env: GITHUB_TOKEN
```

**Example - Valid:**
```yaml
extends:
  - url: https://example.com/team-base.yml
    auth:
      type: bearer
      token_env: GITHUB_TOKEN
```

---

### invalid-auth

**Severity:** Error
**Auto-fix:** No

Validates `auth:` blocks under `scripts:`, `extends:`, and HTTP `template_sources:` entries. Git sources ignore `auth:`, so this rule skips them.

**Checks:**
- `token_env` names an environment variable and is not empty or only spaces (Error)

`bivvy run` also refuses to start when any of these errors are
present, before it downloads anything, and exits with code `2`.
See [Sign in to a private GitHub repository](../configuration/index.md#sign-in-to-a-private-github-repository).

**Example - Invalid:**
```yaml
template_sources:
  - url: https://example.com/templates.yml
    auth:
      type: bearer
      token_env: ""
```

**Example - Valid:**
```yaml
template_sources:
  - url: https://example.com/templates.yml
    auth:
      type: bearer
      token_env: GITHUB_TOKEN
```

---

## IDE Integration

### VS Code

Use the SARIF Viewer extension to see lint results inline:

```bash
bivvy lint --format=sarif > bivvy.sarif
```

### GitHub Actions

Upload SARIF results to GitHub Code Scanning:

```yaml
- name: Lint Bivvy config
  run: bivvy lint --format=sarif > bivvy.sarif
- uses: github/codeql-action/upload-sarif@v2
  with:
    sarif_file: bivvy.sarif
```

## JSON Output Schema

The JSON output format includes:

```json
{
  "diagnostics": [
    {
      "rule_id": "circular-dependency",
      "severity": "error",
      "message": "Circular dependency detected: a -> b -> a",
      "file": ".bivvy/config.yml",
      "line": 5,
      "column": 3,
      "suggestion": null
    }
  ],
  "summary": {
    "total": 1,
    "errors": 1,
    "warnings": 0,
    "hints": 0
  }
}
```
