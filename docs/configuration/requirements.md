---
title: Requirements
description: Declaring and detecting system-level prerequisites
---

# Requirements

Requirements declare the system-level tools a step needs before it can
run, such as Ruby, Node.js, PostgreSQL, or Docker. Bivvy looks for them right
before it runs the step, and offers to install missing ones.

## Declaring requirements

Add a `tools:` list to any step. The canonical field name is `tools`;
the legacy name `requires` is still accepted as an alias.

```yaml
steps:
  bundle_install:
    command: bundle install
    tools:
      - ruby

  database_setup:
    command: rails db:setup
    tools:
      - ruby
      - postgres-server
```

## Built-in requirements

Bivvy ships with 33 built-in requirement definitions covering language
runtimes, version managers, services, and common CLI tools.

### Language runtimes

For Ruby, Node.js, and Python, Bivvy also finds versions that a version manager
installed (mise, rbenv, nvm, pyenv, asdf, volta, or fnm).

| Name | Check | Installed with |
|------|-------|------------------|
| `ruby` | Ruby found on your `PATH` or in a version manager | [Your version manager, or mise](#which-version-is-installed) |
| `node` | Node.js found on your `PATH` or in a version manager | [Your version manager, or mise](#which-version-is-installed) |
| `python` | Python (3 or 2) found on your `PATH` or in a version manager | [Your version manager, or mise](#which-version-is-installed) |
| `rust` | `rustc --version` succeeds | `rust-install` (macOS, Linux) |
| `go` | `go version` succeeds | - |
| `java` | `java -version` succeeds | - |
| `elixir` | `elixir --version` succeeds | - |
| `swift` | `swift --version` succeeds | - |
| `dart` | `dart --version` succeeds | - |
| `flutter` | `flutter --version` succeeds | - |
| `dotnet` | `dotnet --version` succeeds | - |
| `deno` | `deno --version` succeeds | - |
| `php` | `php --version` succeeds | - |

### Database client tools

| Name | Check | Installed with |
|------|-------|------------------|
| `postgres` | `psql --version` succeeds | `postgres-install` (needs Homebrew or apt) |

### Services

Bivvy checks whether a service answers. It never installs or starts one.

| Name | Check |
|------|-------|
| `postgres-server` | `pg_isready -q` succeeds |
| `redis-server` | `redis-cli ping` succeeds |

### Container tools

| Name | Check | Installed with |
|------|-------|------------------|
| `docker` | `docker info` succeeds | `docker-install` (Linux only) |

### Build / package tools

| Name | Check | Installed with |
|------|-------|------------------|
| `bundler` | `bundle --version` succeeds | - |
| `mvn` | `mvn --version` succeeds | - |
| `terraform` | `terraform version` succeeds | - |
| `helm` | `helm version` succeeds | - |
| `ansible` | `ansible --version` succeeds | - |
| `pulumi` | `pulumi version` succeeds | - |
| `pre-commit` | `pre-commit --version` succeeds | - |
| `diesel` | `diesel --version` succeeds | - |

### Package and version managers

| Name | Check | Installed with |
|------|-------|------------------|
| `brew` | `brew --version` succeeds | `brew-install` |
| `mise` | `mise --version` succeeds | `mise-install` |
| `asdf` | `asdf --version` succeeds | - |
| `rbenv` | `rbenv --version` succeeds | - |
| `nvm` | nvm can be loaded from `NVM_DIR` or `~/.nvm` | - |
| `fnm` | `fnm --version` succeeds | - |
| `pyenv` | `pyenv --version` succeeds | - |
| `volta` | `volta --version` succeeds | - |

Bivvy can't install a tool with a `-` in the last column. If one is missing,
Bivvy blocks the step and shows how to get it.

The names in the last column, such as `rust-install`, are
[install templates](../templates/builtin.md#install-templates).

## When Bivvy looks for a tool

Bivvy looks for a step's tools when:

- the step has to run
- it needs the step's [recorded results](state.md#recorded-results), because these
  don't count while a tool is missing
- the step's `precondition` fails, and a missing tool can be the cause

Bivvy does not look for the tools of a step whose `check` or `satisfied_when`
passes. There are two exceptions, because these need recorded results too:

- another step lists the step in `requires_passed`
- the check is a `change` check with `target: .`

Bivvy never asks about a tool for a step that it skips.

If a `check` fails because its command needs the missing tool, Bivvy offers the
tool, and then runs the check again. If the check now passes, the step is skipped.

A `--dry-run` does not look for the tools of the steps it shows. It only looks for
the tools of a step that is not part of the run, if a step in the run lists it in
`requires_passed`. It never offers to install a tool.

## What happens when a tool is not ready

| Situation | In a terminal | When nobody can be asked |
|---|---|---|
| **Missing**, and Bivvy can install it | Asks whether to install it | Blocks the step |
| **Missing**, and Bivvy can't install it | Blocks the step | Blocks the step |
| **A service is not running** | Blocks the step and shows how to start it | The same |
| **Installed by a version manager that is not active** in your shell | Uses it without asking | The same |
| **Only the system's own version is active** (Ruby, Node.js, Python) | Warns, and [asks about a managed version](#a-system-version-is-in-use). If you say no, uses the system version. | Warns and uses the system version |

A step that is blocked does not run. Steps that depend on it are blocked too.
All other steps continue. The run exits with code `6`, or `1` if a step also
failed.

### Tools of an inactive version manager

A version manager such as volta or rbenv may be installed but not set up in the
shell you use. Bivvy finds the tool and uses it for the rest of the run: in
checks, in hooks, and in the commands of this step and later ones. It installs
nothing and does not change your shell.

If the version manager already has the version your project needs, Bivvy uses it
too, instead of offering to install it.

### A system version is in use

If your `PATH` has a system version of Ruby, Node.js, or Python, such as
`/usr/bin/ruby`, your steps get that version, and Bivvy warns about it. In a
terminal, Bivvy then asks one of these questions:

- `Use the managed version of ruby that mise already has?` Bivvy uses it for the
  rest of the run.
- `Install a managed version of ruby?` Bivvy installs it and uses it.

If you say no, or if it doesn't work, the step runs with the system version.

### Docker says no

If Docker is installed but doesn't answer, start Docker. Bivvy doesn't offer to
install it again.

On Linux, Docker may refuse your user. The message then tells you to join the
`docker` group. Run this command, then sign out and in again:

```bash
sudo usermod -aG docker $USER
```

## How Bivvy installs a tool

Bivvy asks before it installs anything, and shows the exact command:

```text
Install ruby? (mise install ruby)
```

- If the tool needs another one first, such as mise for Ruby, Bivvy asks about
  that one first.
- A command with several lines is shown above the question.
- After the install, Bivvy looks for the tool again. The step runs only if the
  tool is found.

### Which version is installed

For Ruby, Node.js, and Python, Bivvy uses the version manager you have, and
installs the version your project asks for:

| Version manager | Where the version comes from | If no version is set |
|---|---|---|
| mise | Your mise config or `.tool-versions`, then `.ruby-version`, `.node-version`, `.nvmrc`, or `.python-version` | Installs the latest version |
| nvm | `.nvmrc`, then `.node-version` | Installs the latest version |
| volta | `volta.node` in `package.json`, then `.node-version` or `.nvmrc` | Installs the latest LTS version |
| fnm | `.node-version`, `.nvmrc`, or `engines.node` in `package.json` | Can't install |
| rbenv | `.ruby-version` | Can't install |
| pyenv | `.python-version` | Can't install |
| asdf | `.tool-versions` | Can't install |

- If you have several managers, Bivvy picks the first one that can install. For
  Ruby it tries rbenv, mise, and asdf. For Node.js it tries volta, nvm, fnm, mise,
  and asdf. For Python it tries pyenv, mise, and asdf.
- If you have none, Bivvy offers mise.
- If your manager can't install, the message names the file in which to set the
  version.
- volta also makes the installed version its default. The question says so.
- For volta, write the version as a number, such as `22.11.0`, or as `lts` or
  `latest`. It can't read names such as `lts/jod`.

### What the messages mean

Each message names the tool, says what is wrong, and says what to do next:

```text
Blocked (demo is missing: bivvy can't install it). Next: Get demo, then run bivvy again
```

| Message | What it means |
|---|---|
| `is missing: you declined the install` | You answered no |
| `is missing: the install failed` | The install command failed. Its output is above the message. |
| `is still missing after the install` | The install worked, but Bivvy can't find the tool yet. Open a new shell. |
| `is missing: bivvy can't install it` | Install it yourself |
| `is missing: the install needs a network, and there is none` | Connect to a network |
| `is missing: nobody can be asked about installing it` | Run Bivvy in a terminal, or install the tool first |
| `is not running` | Start the service |
| `is installed but not active in this shell` | Bivvy found the tool but could not use it. Do what the message says next, such as setting up the version manager in your shell. |

If the name is not known to Bivvy, the message tells you to define it under
`requirements` or to correct it.

To answer the install question ahead of time, see
[Answer Questions With Environment Variables](../commands/run.md#answer-questions-with-environment-variables).

## Custom requirements

Define project-specific requirements at the config root:

```yaml
requirements:
  elasticsearch:
    check:
      type: service_reachable
      command: "curl -sf http://localhost:9200/_cluster/health"
    install_hint: "Install Elasticsearch: https://elastic.co/downloads"

  graphviz:
    check:
      type: command_succeeds
      command: "dot -V"
    install_command: "brew install graphviz"
    install_hint: "Install Graphviz: https://graphviz.org/download"
```

### Check types

| Type | Fields | Description |
|------|--------|-------------|
| `command_succeeds` | `command` | Runs a shell command, passes on exit code 0 |
| `file_exists` | `path` | Checks if a file or directory exists |
| `service_reachable` | `command` | Runs a command that probes a service |

### Custom requirement fields

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `check` | object | yes | How to verify the requirement is satisfied |
| `install_command` | string | no | Command that installs the tool. Bivvy asks before it runs it. |
| `install_template` | string | no | Template whose command installs the tool. Used only when `install_command` is not set. |
| `install_hint` | string | no | What to tell the user when the tool is missing. Bivvy only shows it and never runs it. |

### Let Bivvy install your tool

Set `install_command`. It runs in your project folder and gets the variables from
`settings.env` and `settings.env_file`, so it can use a token, for example.

- Values of [secret variables](secrets.md) are masked in the question and in the
  output of the command.
- When there are secrets to mask, some programs may show questions late, or drop
  colors and progress bars.
- Bivvy ignores `install_command` when the check is `service_reachable`, because it
  never installs services.

### Use an install template instead

`install_template` can name one of your own templates or a
[built-in one](../templates/builtin.md#install-templates). A built-in template must
install the tool that the requirement checks. `brew-install`, for example, installs
Homebrew itself, not a package. Otherwise Bivvy makes no offer, and
`bivvy lint` warns.

Bivvy also makes no offer when the template does not support your system. Install
templates don't get your project's variables.

## Provided requirements

If you know a tool is there, an environment can skip looking for it. Bivvy then
neither checks for it nor asks about it:

```yaml
settings:
  environments:
    ci:
      provided_requirements:
        - docker
        - postgres-server
        - redis-server
    docker:
      provided_requirements:
        - docker
```

This is especially useful for CI pipelines and containers where tools are
pre-installed or managed externally. See
[Environments](environments.md) for more.
