# Built-in Templates

Bivvy ships dozens of built-in templates for common development tools. When you run `bivvy init`, applicable templates are auto-detected based on files in your project, and you can also reference them by name in `.bivvy/config.yml`.

> Every template is referenced by its full name (`yarn-install`, `bundle-install`, `cargo-build`, …). There are no short-name aliases. When two categories define the same name (e.g. `version-bump`), prefix it with the category (`rust/version-bump`).

## System Package Managers

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `brew-bundle` | macOS, Linux | `Brewfile` | `brew bundle install` |
| `apt-install` | Linux | `apt-get` available | `sudo apt-get install -y` |
| `yum-install` | Linux | `yum` available | `sudo yum install -y` |
| `pacman-install` | Linux | `pacman` available | `sudo pacman -S --noconfirm` |

## Windows Package Managers

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `choco-install` | Windows | `choco` available | `choco install -y` |
| `scoop-install` | Windows | `scoop` available | `scoop install` |

## Version Managers

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `mise-tools` | macOS, Linux, Windows | `.mise.toml`, `mise.toml` | `mise install` |
| `asdf-tools` | macOS, Linux | `.tool-versions` | `asdf install` |
| `volta-setup` | macOS, Linux, Windows | `volta` available | `volta install node` |
| `fnm-setup` | macOS, Linux, Windows | `.nvmrc`, `.node-version` | `fnm install && fnm use` |
| `nvm-node` | macOS, Linux | `.nvmrc` | `nvm install` |
| `rbenv-ruby` | macOS, Linux | `.ruby-version` | `rbenv install --skip-existing` |
| `pyenv-python` | macOS, Linux | `.python-version` | `pyenv install --skip-existing` |

## Ruby

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `bundle-install` | macOS, Linux, Windows | `Gemfile` | `bundle install` |
| `rails-db` | macOS, Linux, Windows | `bin/rails`, `config/routes.rb` | `bundle exec rails db:prepare` |
| `ruby/version-bump` | macOS, Linux, Windows | - | `bump "${bump}" --no-commit` |

## Node.js

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `yarn-install` | macOS, Linux, Windows | `yarn.lock` | `yarn install` |
| `npm-install` | macOS, Linux, Windows | `package-lock.json`, `package.json` | `npm install` |
| `pnpm-install` | macOS, Linux, Windows | `pnpm-lock.yaml` | `pnpm install` |
| `bun-install` | macOS, Linux, Windows | `bun.lockb` | `bun install` |
| `nextjs-build` | macOS, Linux, Windows | `next.config.js`, `next.config.mjs`, `next.config.ts` | `npx next build` |
| `vite-build` | macOS, Linux, Windows | `vite.config.ts`, `vite.config.js`, `vite.config.mjs` | `npx vite build` |
| `remix-build` | macOS, Linux, Windows | `remix.config.js`, `remix.config.ts` | `npx remix build` |
| `node/version-bump` | macOS, Linux, Windows | - | `npm version "${bump}" --no-git-tag-version` |

## Python

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `pip-install` | macOS, Linux, Windows | `requirements.txt`, `pyproject.toml` | `pip install -r requirements.txt` |
| `poetry-install` | macOS, Linux, Windows | `poetry.lock` | `poetry install` |
| `uv-sync` | macOS, Linux, Windows | `uv.lock` | `uv sync` |
| `django-migrate` | macOS, Linux, Windows | `manage.py` | `python manage.py migrate` |
| `alembic-migrate` | macOS, Linux, Windows | `alembic.ini` | `alembic upgrade head` |
| `python/version-bump` | macOS, Linux, Windows | - | `bump-my-version bump "${bump}" --no-commit --no-tag` |

## PHP

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `composer-install` | macOS, Linux, Windows | `composer.json` | `composer install` |
| `laravel-setup` | macOS, Linux, Windows | Laravel project files | Copies `.env.example` to `.env` and runs `php artisan key:generate` if there is no key |
| `php/version-bump` | macOS, Linux, Windows | - | Updates `version` in `composer.json` |

## Rust

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `cargo-build` | macOS, Linux, Windows | `Cargo.toml` | `cargo build` |
| `diesel-migrate` | macOS, Linux, Windows | `diesel.toml` | `diesel setup && diesel migration run` |
| `rust/version-bump` | macOS, Linux, Windows | - | `cargo set-version` (requires [cargo-edit](https://github.com/killercup/cargo-edit)) |

## Go

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `go-mod-download` | macOS, Linux, Windows | `go.mod` | `go mod download` |
| `go/version-bump` | macOS, Linux, Windows | - | Prints the next version tag (`vX.Y.Z`) |

## Swift

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `swift-resolve` | macOS, Linux | `Package.swift` | `swift package resolve` |
| `swift/version-bump` | macOS | - | `agvtool new-marketing-version …` |

## Java

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `maven-resolve` | macOS, Linux, Windows | `pom.xml` | `mvn dependency:resolve` |
| `java/version-bump` | macOS, Linux, Windows | - | Updates the version in `pom.xml` with the Maven versions plugin |

## Kotlin / Gradle

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `gradle-deps` | macOS, Linux, Windows | `build.gradle`, `build.gradle.kts`, `settings.gradle*` | `./gradlew dependencies` |
| `spring-boot-build` | macOS, Linux, Windows | `application.properties`, `application.yml` | `./gradlew build -x test` |
| `kotlin/version-bump` | macOS, Linux, Windows | - | Updates `version` in `gradle.properties` or `build.gradle.kts` |

## Elixir

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `mix-deps-get` | macOS, Linux, Windows | `mix.exs` | `mix deps.get` |
| `elixir/version-bump` | macOS, Linux, Windows | - | Updates `version:` in `mix.exs` |

## .NET

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `dotnet-restore` | macOS, Linux, Windows | `*.sln`, `*.csproj` | `dotnet restore` |
| `dotnet/version-bump` | macOS, Linux, Windows | - | Updates `<Version>` in `*.csproj` |

## Dart / Flutter

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `dart-pub-get` | macOS, Linux, Windows | `pubspec.yaml` | `dart pub get` |
| `flutter-pub-get` | macOS, Linux, Windows | `pubspec.yaml` (with Flutter SDK) | `flutter pub get` |

## Deno

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `deno-install` | macOS, Linux, Windows | `deno.json`, `deno.jsonc` | `deno install` |

## Database Migrations

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `rails-db` | macOS, Linux, Windows | `bin/rails`, `config/routes.rb` | `bundle exec rails db:prepare` |
| `prisma-migrate` | macOS, Linux, Windows | `prisma/schema.prisma` | `npx prisma migrate dev` |
| `diesel-migrate` | macOS, Linux, Windows | `diesel.toml` | `diesel setup && diesel migration run` |
| `alembic-migrate` | macOS, Linux, Windows | `alembic.ini` | `alembic upgrade head` |
| `django-migrate` | macOS, Linux, Windows | `manage.py` | `python manage.py migrate` |

## Containers & Orchestration

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `docker-compose-up` | macOS, Linux, Windows | `compose.yml`, `docker-compose.yml` | `docker compose up -d` |
| `helm-deps` | macOS, Linux, Windows | `Chart.yaml` | `helm dependency update` |

## Infrastructure as Code

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `terraform-init` | macOS, Linux, Windows | `*.tf` | `terraform init` |
| `cdk-synth` | macOS, Linux, Windows | `cdk.json` | `cdk synth` |
| `pulumi-install` | macOS, Linux, Windows | `Pulumi.yaml` | `pulumi install` |
| `ansible-install` | macOS, Linux | `ansible.cfg`, `playbook.yml` | `ansible-galaxy install -r requirements.yml` |

## Artifact Audits

Post-build security audits that scan for source maps, secrets, debug symbols, and other files that should not ship to production. See the [Artifact Audits guide](../guides/artifact-audits.md) for usage examples.

| Template | Platforms | Detects | Checks |
|----------|-----------|---------|--------|
| `node-artifact-audit` | macOS, Linux, Windows | `package.json` | Source maps, `.env`, secrets in JS, `node_modules` in dist |
| `rust-artifact-audit` | macOS, Linux, Windows | `Cargo.toml` | Debug symbols, `.pdb` files, debug profile config |
| `python-artifact-audit` | macOS, Linux, Windows | `pyproject.toml` | Secrets in wheels/sdists, `.env`, `__pycache__`, test files |
| `go-artifact-audit` | macOS, Linux, Windows | `go.mod` | DWARF symbols, embedded paths, embedded secrets |
| `java-artifact-audit` | macOS, Linux, Windows | `pom.xml` | Source in JARs, debug info, hardcoded secrets |
| `dotnet-artifact-audit` | macOS, Linux, Windows | `*.sln`, `*.csproj` | `.pdb` files, Development config, `web.config debug=true` |
| `docker-artifact-audit` | macOS, Linux | `compose.yml` | `.env`, `.git`, SSH keys, source maps in images |
| `ruby-artifact-audit` | macOS, Linux, Windows | `Gemfile` | Credentials in gems, `master.key`, broad globs |
| `php-artifact-audit` | macOS, Linux, Windows | `composer.json` | `APP_DEBUG=true`, dev deps, `phpinfo()` |
| `elixir-artifact-audit` | macOS, Linux | `mix.exs` | Hardcoded secrets, dev/test config in release |
| `swift-artifact-audit` | macOS, Linux | `Package.swift` | Debug symbols, dSYM bundles, embedded secrets |

## Cross-cutting Tools

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `env-copy` | macOS, Linux, Windows | `.env.example`, `.env.sample`, `.env.template` | `cp -n .env.example .env` (and fallbacks) |
| `pre-commit-install` | macOS, Linux | `.pre-commit-config.yaml` | `pre-commit install` |

## Monorepo / Workspace

| Template | Platforms | Detects | Command |
|----------|-----------|---------|---------|
| `nx-build` | macOS, Linux, Windows | `nx.json` | `npx nx reset && npx nx run-many --target=build --all --skip-nx-cache` (needs the input `output`) |
| `turbo-build` | macOS, Linux, Windows | `turbo.json` | `npx turbo build` (needs the input `output`) |
| `lerna-bootstrap` | macOS, Linux, Windows | `lerna.json` | `npx lerna bootstrap` |

## Example Usage

```yaml
steps:
  deps:
    template: brew-bundle
  ruby:
    template: bundle-install
    depends_on: [deps]
  node:
    template: yarn-install
    depends_on: [deps]
```

## When Each Template Runs

Bivvy skips a template's step while its work is done. These tables say how Bivvy
decides. To change it for your step, see
[Override Template Values](index.md#override-template-values).

"Its files" are the files listed in the last column. If one of them changes, the
step runs again. A step also runs again when its command or settings change.

### Dependencies

These steps are skipped while the listed thing exists and their files are unchanged:

| Template | What must exist | Its files |
|---|---|---|
| `npm-install` | `node_modules` | Every `package.json`, `package-lock.json`, `npm-shrinkwrap.json`, `.npmrc` |
| `yarn-install` | `node_modules` or `.pnp.cjs` | Every `package.json`, `yarn.lock`, `.yarnrc`, `.yarnrc.yml`, `.npmrc` |
| `pnpm-install` | `node_modules` | Every `package.json`, `pnpm-lock.yaml`, `pnpm-workspace.yaml`, `.npmrc`, `.pnpmfile.cjs` |
| `bun-install` | `node_modules` | Every `package.json`, `bun.lock`, `bun.lockb`, `bunfig.toml`, `.npmrc` |
| `lerna-bootstrap` | `node_modules` | `lerna.json`, every `package.json`, and the npm, yarn, and pnpm lock files |
| `composer-install` | `vendor/autoload.php` | `composer.json`, `composer.lock` |
| `poetry-install` | The project's Poetry environment | `pyproject.toml`, `poetry.lock`, `poetry.toml` |
| `mix-deps-get` | `deps` | Every `mix.exs`, `mix.lock` |
| `dotnet-restore` | `project.assets.json` for every project in the solution | The solution, project, and NuGet files |
| `dart-pub-get`, `flutter-pub-get` | `.dart_tool/package_config.json` | Every `pubspec.yaml`, `pubspec.lock`, `pubspec_overrides.yaml` |
| `gradle-deps` | `.gradle` | The Gradle build, settings, properties, and lock files, `gradle/`, `buildSrc/` |
| `swift-resolve` | `.build` | `Package.swift`, `Package.resolved` |
| `helm-deps` | Every chart dependency | `Chart.yaml`, `Chart.lock` |
| `terraform-init` | `.terraform` | Every `.tf` and `.tf.json` file, `.terraform.lock.hcl` |
| `pre-commit-install` | The Git hook | `.pre-commit-config.yaml` |

These steps ask the tool itself. They are skipped while the command succeeds:

| Template | Command |
|---|---|
| `brew-bundle` | `brew bundle check` |
| `bundle-install` | `bundle check` |
| `pip-install` | `pip install --dry-run --no-index -r requirements.txt`, when it finds nothing to install |
| `uv-sync` | `uv sync --check` |
| `go-mod-download` | `go mod download` with downloads turned off |
| `maven-resolve` | `mvn -o -q dependency:resolve` |

### Tool versions

| Template | Skipped while |
|---|---|
| `mise-tools` | `mise install --dry-run-code` finds nothing to install |
| `asdf-tools` | asdf has every tool in `.tool-versions` |
| `volta-setup` | Volta has a Node.js version |
| `fnm-setup` | fnm has the project's Node.js version |

### Builds

These steps are skipped while the build's output exists and no project file changed.
The output itself doesn't count as a project file.

| Template | Output |
|---|---|
| `cargo-build` | `target/debug` |
| `vite-build` | `dist` |
| `nextjs-build` | `.next/BUILD_ID` |
| `remix-build` | `build/index.js` |
| `spring-boot-build` | `build/libs`. For projects with a single module. |
| `cdk-synth` | `cdk.out/manifest.json` |
| `turbo-build`, `nx-build` | The path you set in the input `output` |

If the build creates files elsewhere, they count as project files unless
`.gitignore` ignores them. The step then runs again.

### turbo-build and nx-build

These templates can't know what your build creates, so you have to say it. Without
the input `output`, a run that includes the step, or a step that requires it, stops
with exit code `2`:

```yaml
steps:
  web:
    template: turbo-build
    inputs:
      output: apps/web/dist
```

- Write the path of a file or folder, relative to your project folder.
- If the build creates several, name one that shows the build has finished. Let
  `.gitignore` ignore the others.

### Databases

These steps ask the tool whether migrations are pending:

| Template | Skipped while |
|---|---|
| `rails-db` | `bundle exec rails db:abort_if_pending_migrations` succeeds |
| `prisma-migrate` | `npx prisma migrate status` succeeds, and the schema and migration files are unchanged |
| `diesel-migrate` | `diesel migration pending` prints `false` |
| `alembic-migrate` | `alembic current --check-heads` succeeds |
| `django-migrate` | `python manage.py migrate --check` succeeds. Blocked without `manage.py`. |

### Services and files

| Template | Skipped while |
|---|---|
| `docker-compose-up` | Every service runs, and the Compose files and `.env` are unchanged. A finished job counts only if another service waits for it with `service_completed_successfully`. |
| `env-copy` | `.env` exists |
| `laravel-setup` | `.env` has an `APP_KEY`. The step never replaces a key. |

### System packages

`apt-install`, `yum-install`, `pacman-install`, `choco-install`, and
`scoop-install` install nothing until you add your packages to the command:

```yaml
steps:
  packages:
    template: apt-install
    command: "sudo apt-get install -y libpq-dev"
```

These steps run whenever the list of installed packages has changed since they last
passed. An install changes that list itself, so the step runs once more the next
time. After that it is skipped. With `sudo`, it can ask for your password each time
it runs.

### Templates That Always Run

- The [artifact audits](../guides/artifact-audits.md)
- The [version-bump templates](#version-bump-templates)
- `deno-install`, `pulumi-install`, and `ansible-install`. The last one is blocked
  without `requirements.yml`.

## version-bump templates

Each language has its own `version-bump` template. Write the language in front of
the name:

```yaml
steps:
  bump-version:
    template: rust/version-bump
    inputs:
      bump: minor
```

- Set `bump` to `patch`, `minor`, `major`, or a full version such as `1.5.0`.
- If you leave `bump` out, Bivvy asks for it in a terminal. When nobody can be
  asked, such as in CI, the run stops with exit code `1`.
- The step changes the version every time it runs.

| Template | Blocked without |
|---|---|
| `ruby/version-bump` | The `bump` gem |
| `node/version-bump` | `npm` |
| `python/version-bump` | [bump-my-version](https://github.com/callowayproject/bump-my-version) |
| `php/version-bump` | `composer.json` |
| `rust/version-bump` | [cargo-edit](https://github.com/killercup/cargo-edit) |
| `java/version-bump` | `pom.xml` |
| `kotlin/version-bump` | `build.gradle.kts` or `gradle.properties` |
| `elixir/version-bump` | `mix.exs` |
| `dotnet/version-bump` | A `.csproj` file |
| `swift/version-bump` | `agvtool` and an Xcode project |

`go/version-bump` only prints the next version tag. Create the tag yourself.

If a template can't read the current version, it stops and changes nothing. Set
`bump` to the full new version instead.

## Install Templates

These templates install a tool. Bivvy uses them when a step needs a
[tool that is missing](../configuration/requirements.md#how-bivvy-installs-a-tool).
You can also use them in a step of your own. Such a step is skipped while its check
passes:

| Template | Installs | Platforms | Skipped while |
|----------|----------|-----------|---------------|
| `brew-install` | Homebrew | macOS, Linux | `brew --version` succeeds |
| `mise-install` | mise | macOS, Linux | `mise --version` succeeds |
| `rust-install` | Rust, with rustup | macOS, Linux | `rustc --version` succeeds |
| `docker-install` | Docker Engine | Linux | `docker --version` succeeds |
| `postgres-install` | PostgreSQL, with Homebrew or apt, and starts it | macOS, Linux | `pg_isready` succeeds |
| `redis-install` | Redis, with Homebrew or apt, and starts it | macOS, Linux | `redis-cli ping` succeeds |
| `brew-node`, `brew-python`, `brew-ruby`, `brew-go`, `brew-php`, `brew-elixir` | The language, with Homebrew | macOS, Linux | Homebrew has the package |
| `mise-node`, `mise-python`, `mise-ruby`, `mise-php`, `mise-elixir` | The language, with mise | macOS, Linux | mise has the project's version |
| `asdf-node`, `asdf-python`, `asdf-ruby`, `asdf-php`, `asdf-elixir` | The language, with asdf | macOS, Linux | asdf has the project's version |
| `nvm-node` | Node.js, with nvm | macOS, Linux | nvm has the project's version |
| `fnm-node` | Node.js, with fnm | macOS, Linux, Windows | fnm has the project's version |
| `volta-node` | Node.js, with Volta | macOS, Linux, Windows | Volta has a Node.js version |
| `rbenv-ruby` | Ruby, with rbenv | macOS, Linux | rbenv has the project's version |
| `pyenv-python` | Python, with pyenv | macOS, Linux | pyenv has the project's version |

- The check also finds a tool in the folder where its installer puts it, such as
  `~/.cargo/bin`, before your shell knows that folder.
- `docker-install` does not check that you can use Docker. If a later step can't, Bivvy
  [says why](../configuration/requirements.md#what-the-messages-mean).
- The `brew-*` templates install Homebrew's package even if you already have the
  language from somewhere else.
- `mise-elixir` and `asdf-elixir` install Erlang too, because Elixir needs it.

## Next Steps

- [Override Template Values](index.md#override-template-values)
- [Create your own template](index.md#creating-custom-templates)
