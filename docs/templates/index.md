# Templates

Templates define reusable setup steps. Bivvy ships dozens of built-in templates covering system package managers, version managers, language-specific dependency tools, database migrations, containers, infrastructure as code, and monorepo tools. You can also create your own.

## Using Templates

Reference a template in your step configuration by its name:

```yaml
steps:
  deps:
    template: yarn-install
```

When you run `bivvy init`, templates are auto-detected based on files in your project (e.g. `Gemfile` triggers `bundle-install`, `package-lock.json` triggers `npm-install`, `yarn.lock` triggers `yarn-install`).

> Template names are the long form, like `yarn-install`, `bundle-install`, `cargo-build`, `mise-tools`, `nextjs-build`. There is no alias mechanism - short names like `yarn` or `cargo` will not resolve.

## Available Built-in Templates

| Category | Templates |
|----------|-----------|
| System | `brew-bundle`, `apt-install`, `yum-install`, `pacman-install` |
| Windows | `choco-install`, `scoop-install` |
| Version managers | `mise-tools`, `asdf-tools`, `volta-setup`, `fnm-setup`, `nvm-node`, `rbenv-ruby`, `pyenv-python` |
| Ruby | `bundle-install`, `rails-db`, `ruby/version-bump` |
| Node.js | `yarn-install`, `npm-install`, `pnpm-install`, `bun-install`, `nextjs-build`, `vite-build`, `remix-build`, `prisma-migrate`, `node/version-bump` |
| Python | `pip-install`, `poetry-install`, `uv-sync`, `django-migrate`, `alembic-migrate`, `python/version-bump` |
| PHP | `composer-install`, `laravel-setup`, `php/version-bump` |
| Rust | `cargo-build`, `diesel-migrate`, `rust/version-bump` |
| Go | `go-mod-download`, `go/version-bump` |
| Swift | `swift-resolve`, `swift/version-bump` |
| Java | `maven-resolve`, `java/version-bump` |
| Kotlin / Gradle | `gradle-deps`, `spring-boot-build`, `kotlin/version-bump` |
| Elixir | `mix-deps-get`, `elixir/version-bump` |
| .NET | `dotnet-restore`, `dotnet/version-bump` |
| Dart / Flutter | `dart-pub-get`, `flutter-pub-get` |
| Deno | `deno-install` |
| Database migrations | `rails-db`, `prisma-migrate`, `diesel-migrate`, `alembic-migrate`, `django-migrate` |
| Containers | `docker-compose-up`, `helm-deps` |
| Infrastructure as Code | `terraform-init`, `cdk-synth`, `pulumi-install`, `ansible-install` |
| Artifact audits | `node-artifact-audit`, `rust-artifact-audit`, `python-artifact-audit`, `go-artifact-audit`, `java-artifact-audit`, `dotnet-artifact-audit`, `docker-artifact-audit`, `ruby-artifact-audit`, `php-artifact-audit`, `elixir-artifact-audit`, `swift-artifact-audit` |
| Cross-cutting | `env-copy`, `pre-commit-install` |
| Monorepo / Workspace | `nx-build`, `turbo-build`, `lerna-bootstrap` |

See [Built-in Templates](builtin.md) for full details on each template.

> Several languages define their own `version-bump` template. When referencing one, qualify it with the category (e.g. `template: rust/version-bump`) so the registry resolves the correct one. An unqualified `version-bump` returns the first match across categories.

## Template Resolution Order

Templates are resolved in this order (first match wins):

1. **Project templates** - `.bivvy/templates/steps/`
2. **User templates** - `~/.bivvy/templates/steps/`
3. **Remote templates** - fetched from configured sources
4. **Built-in templates** - bundled with Bivvy

References can be unqualified (`yarn-install`) or qualified by category (`node/yarn-install`). A qualified reference must match both the name and the category.

## Override Template Values

A step uses every value of its template that it doesn't set itself. Set a value to
replace the template's:

```yaml
steps:
  deps:
    template: yarn-install
    env:
      NODE_ENV: test
```

| Your step | What happens |
|---|---|
| Sets a value | It replaces the template's value |
| Leaves a value out, or sets `null` | The template's value stays |
| Sets an empty list, such as `checks: []`, or `force: false` | The template's value is switched off |
| Sets `env` | Your variables are added. Yours win when both set the same one. |
| Sets `tools` | Your tools are added. You can't remove the template's. |

### Replace the command

If you replace only the `command`, the template's checks stay. They look for what
the template's own command creates, which may not fit yours. Then set the checks too:

```yaml
steps:
  build:
    template: vite-build
    command: "yarn build"
    input_files:
      - "!build/**"
    checks:
      - type: presence
        target: build/index.html
      - type: change
        target: "."
```

`bivvy lint` warns when you replace a command but not its checks.

### Replace the checks

- `check` and `checks` are one setting. If you set either one, both of the
  template's are gone.
- Some templates, such as `laravel-setup`, use `satisfied_when` instead, which
  decides alone. Your `check` is then ignored until you also set
  `satisfied_when: []`.

### Switch off a precondition

Some templates have a [precondition](../configuration/steps.md#preconditions) that
blocks the step, such as "`requirements.yml` must exist". You can't remove it.
Replace it with one that always passes:

```yaml
steps:
  roles:
    template: ansible-install
    precondition:
      type: presence
      target: "."
      kind: file
```

## Template Inputs

Some templates have settings of their own, called inputs. Set them under `inputs:`:

```yaml
steps:
  web:
    template: turbo-build
    inputs:
      output: apps/web/dist
```

If a run includes a step whose checks or `input_files` need a missing input, Bivvy stops
with exit code `2` before it runs anything, and shows the line to add. Other runs still
work. [`bivvy lint`](../commands/lint.md) reports every missing input. Some templates ask for the value in a terminal
instead, such as the [version-bump templates](builtin.md#version-bump-templates).

## Creating Custom Templates

Create `.bivvy/templates/steps/<name>.yml`:

```yaml
name: my-template
description: "My custom setup step"
category: custom

inputs:
  env:
    description: "Environment name"
    type: string
    default: development

step:
  title: "Run my setup"
  command: "my-setup --env ${env}"
  check:
    type: presence
    target: ".setup-complete"
```

A template's `step` can set `title`, `description`, `command`, `env`, `requires`,
`check`, `checks`, `satisfied_when`, `precondition`, `input_files`, `result_key`,
`requires_passed`, `force`, and `rerun_window`. They work as in a
[step](../configuration/steps.md). Tools are listed under `requires`, not `tools`.

You can use an input as `${name}` in commands, in the targets of `presence` and
`change` checks, and in `input_files`.

See the annotated [template reference YAML](../reference/template-reference.yml) for every available field.

## Next Steps

- [Built-in Templates](builtin.md)
- [Remote Template Sources](remote-sources.md)
