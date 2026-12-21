---
title: bivvy templates
description: List available templates
---

# bivvy templates

Lists all available templates from built-in, local, and remote sources, organized by category.

## Usage

```bash
bivvy templates
```

```bash
bivvy templates --category ruby
```

## Options

| Option | Description |
|--------|-------------|
| `--category` | Filter templates by category (e.g., `ruby`, `node`, `python`) |

## What It Shows

Templates are grouped by category. Each template shows its name and a short description:

```
Available Templates

  system — System-level package managers
    brew  Install macOS dependencies from Brewfile
    apt   Install Debian/Ubuntu packages

  ruby — Ruby ecosystem tools
    bundle-install   Install Ruby dependencies using Bundler
    rails-db  Set up Rails database

  node — Node.js ecosystem tools
    yarn-install  Install Node.js dependencies using Yarn
    npm-install   Install Node.js dependencies using npm
    pnpm  Install Node.js dependencies using pnpm
    ...

  rust — Rust ecosystem tools
    cargo-build  Build Rust project with Cargo
    ...

  82 templates available. Use `bivvy add <template>` to add one.
```

## Template Sources

Templates are loaded from multiple sources in priority order:

1. **Project-local** (`.bivvy/templates/steps/`) — highest priority
2. **User-local** (`~/.bivvy/templates/steps/`)
3. **Remote** (configured via `template_sources` in config)
4. **Built-in** (bundled with Bivvy)

Local and remote templates that aren't in the built-in manifest appear under a **custom** category.

Bivvy asks you to approve each new `extends:` and `template_sources:` URL before it downloads it. When no one can answer the question, an unapproved URL stops the command with exit code `2`. Pass `--trust` to approve it. See [Approve remote URLs](../configuration/index.md#approve-remote-urls).

## Categories

Bivvy ships with templates organized in these 23 categories:

| Category | Description |
|----------|-------------|
| `system` | System-level package managers (brew, apt, yum, pacman) |
| `windows` | Windows package managers (chocolatey, scoop) |
| `version_manager` | Version managers (mise, asdf, volta, fnm) |
| `ruby` | Ruby ecosystem (bundle-install, rails-db) |
| `node` | Node.js ecosystem (yarn-install, npm-install, pnpm, bun, and frameworks) |
| `python` | Python ecosystem (pip, poetry, uv, and frameworks) |
| `rust` | Rust ecosystem (cargo-build, diesel-migrate) |
| `go` | Go ecosystem |
| `php` | PHP ecosystem (composer, laravel) |
| `swift` | Swift ecosystem |
| `gradle` | Gradle/Spring Boot |
| `elixir` | Elixir ecosystem (mix) |
| `iac` | Infrastructure as Code (terraform, aws-cdk, pulumi, ansible) |
| `java` | Java ecosystem (maven) |
| `dotnet` | .NET ecosystem |
| `kotlin` | Kotlin ecosystem (version-bump) |
| `dart` | Dart and Flutter |
| `deno` | Deno runtime |
| `containers` | Container orchestration (docker-compose, helm) |
| `audit` | Build artifact security audits (per-language `*-artifact-audit` templates) |
| `common` | Cross-cutting concerns (env-copy, pre-commit) |
| `monorepo` | Monorepo tools (nx, turborepo, lerna) |
| `install` | Runtime and tool installers |

## Examples

List all available templates:

```bash
bivvy templates
```

Show only Python templates:

```bash
bivvy templates --category python
```

## See Also

- [`bivvy add`](./add.md) — Add a template to your project
- [`bivvy init`](./init.md) — Initialize configuration with auto-detected templates
- [Built-in Templates](../templates/builtin.md) — Full reference of all built-in templates
