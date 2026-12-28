# Configuration

Bivvy uses YAML configuration files to define your project setup.

## File Locations

Configuration is loaded and merged in this order (later overrides earlier):

1. Remote base configs (from `extends:`)
2. User global config (`~/.bivvy/config.yml`)
3. Project config (`.bivvy/config.yml`)
4. Split-file step definitions (`.bivvy/steps/*.yml`)
5. Workflow file for the active workflow (`.bivvy/workflows/<name>.yml`)
6. Local overrides (`.bivvy/config.local.yml`), which git ignores

On the first invocation, Bivvy creates `~/.bivvy/config.yml` automatically
if it doesn't already exist. The seeded file contains commented-out
examples of the supported `settings:` keys to make global options
discoverable. Edit it to enable machine-wide defaults, or delete it
freely. Bivvy will recreate it (with only the commented examples) on
the next run, and existing content is never overwritten.

When `bivvy run -w <workflow>` executes, only the workflow file matching
the requested name participates in the merge. Other workflow files in
`.bivvy/workflows/` are not parsed, so a broken sibling cannot prevent
an unrelated workflow from running. See
[Portable Workflow Files](workflows.md#portable-workflow-files) for
the full layout.

### `extends:`

The top-level `extends:` key lets a config inherit shared workflows, steps, and scripts from one or more remote base configs. Each entry is fetched, parsed, and merged before your local file is applied, so local settings always win.

Every Bivvy command asks you to approve each new `extends:` URL before it downloads it. See [Approve remote URLs](#approve-remote-urls).

```yaml
extends:
  - url: https://example.com/team-base.yml
```

To load a config from a private GitHub repository without cloning it, use a GitHub file API URL (a web address that returns one file from a repository). Pass a token from an environment variable with `auth:`:

```yaml
extends:
  - url: https://api.github.com/repos/org/bivvy-config/contents/workflows/commit.yml
    auth:
      type: bearer
      token_env: GITHUB_TOKEN
```

On every run, Bivvy asks the server whether each remote file has changed since the last download and downloads it again only if it has. Unchanged files are reused from the local copy, and changed files are used on that same run. If the server cannot be reached, Bivvy uses the cached copy and prints a warning that it may be out of date. If no cached copy exists, the command fails.

If the server answers with an error, such as 401, 403, 404, or 500, the command fails even when a cached copy exists. A missing token variable also fails the command. Files larger than 10 MB are refused.

Some addresses are refused, such as cloud metadata addresses and private addresses named by a downloaded config. See [Addresses Bivvy refuses](#addresses-bivvy-refuses).

Authentication requires `https://` URLs and is refused over plain HTTP. The token is read from the environment variable at runtime and is never written to the cache, logs, or errors. To send the token in a header of your choice, use `type: header`. See [Authentication](../templates/remote-sources.md#authentication).

Steps can still see the token variable. Name it so it ends in `_TOKEN`, or add it to `settings.secret_env`, so Bivvy hides its value in step output. See [Secret Masking](secrets.md).

### `scripts:`

The top-level `scripts:` key downloads shared script files so steps can run them directly without copying them into every repository. Keys are relative paths inside Bivvy's script directory, so helper files keep their layout next to the main script. Scripts are downloaded only by `bivvy run`, which asks you to approve each new script URL. See [Approve remote URLs](#approve-remote-urls).

```yaml
scripts:
  gate.sh:
    url: https://api.github.com/repos/org/bivvy-config/contents/scripts/gate.sh
    auth:
      type: bearer
      token_env: GITHUB_TOKEN
  gate/common.sh:
    url: https://api.github.com/repos/org/bivvy-config/contents/scripts/gate/common.sh
    auth:
      type: bearer
      token_env: GITHUB_TOKEN
    executable: false

steps:
  check:
    command: "${scripts_dir}/gate.sh check"
```

Every script is checked for changes on every run, with offline fallback and the same HTTPS-only token rules as `extends:`. By default, `executable` is `true` and fetched scripts are marked executable on macOS and Linux. `executable` has no effect on Windows.

Script keys must be relative paths that use forward slashes. They cannot start or end with `/`, contain backslashes, or use `.` or `..` as a folder name (for example `./gate.sh` or `sub/../gate.sh`). `bivvy lint` reports bad keys, and `bivvy run` refuses to start on them before it downloads anything.

Steps can reference fetched scripts in three ways:

- `${scripts_dir}/<key>` - full path to the script inside the downloaded scripts directory
- `${scripts.<key>}` - full path to a specific script declared in `scripts:`
- `$BIVVY_SCRIPTS_DIR` - an environment variable that holds the scripts directory. Bivvy also adds this directory to the end of `PATH`, the list of folders your shell searches for commands, so you can run a script by name.

### Approve remote URLs

The first time any Bivvy command downloads a new `extends:`, `scripts:` or `template_sources:` URL, it asks:

```
Trust remote config from https://example.com/team-base.yml? (y/N)
```

For a script, the question says `script` instead of `config`, and for a template source it says `template source`.

Bivvy remembers each approved URL in `~/.bivvy/trusted_urls.yml`. Approval is for the exact URL, so changing the URL asks again. To stop trusting a URL, delete its line from that file.

To approve new URLs without a question, add `--trust`. This command runs your setup and approves and remembers every new URL it meets:

```bash
bivvy run --trust
```

When no one can answer the question, a new URL stops the command with exit code `2`. This happens when Bivvy is not running in a terminal, in CI systems that Bivvy detects, with `bivvy run --non-interactive`, with `--json`, and with `bivvy lint --format json` or `--format sarif`. The error reads:

```
Untrusted remote config URL: <url>. Use --trust to auto-approve or run interactively to confirm.
```

If you answer "no" to the question, Bivvy stops with `Untrusted remote config URL rejected by user: <url>`. The command exits with code `2`. Add `--trust` to CI commands that use remote configs, scripts, or template sources.

### Addresses Bivvy refuses

Bivvy refuses some addresses so that a downloaded config cannot make it read from your machine, your private network, or your cloud server's settings. These rules apply to `extends:`, `scripts:` and `template_sources:` URLs. Bivvy checks each address before it sends anything there. A refused address stops a command that would download it with exit code `2`. `bivvy lint` reports some refused addresses as lint errors instead and exits with code `1`, as described at the end of this section.

Cloud metadata addresses are always refused, in any config. Cloud servers keep their own settings and passwords at these addresses, and no real config lives there:

- `169.254.x.x`, such as `169.254.169.254`
- `100.100.100.200`
- `fd00:ec2::254`
- IPv6 addresses from `fe80::` to `febf::` written in a URL
- `metadata.google.internal`

Local and private addresses are refused only when a downloaded config names the URL. This includes `scripts:` and `template_sources:` entries that come from a downloaded config. These addresses are:

- `localhost`, and names that end in `.localhost`
- `metadata` and `instance-data`
- `127.x.x.x`, `0.0.0.0`, `::1`, and `::`
- `10.x.x.x`, `172.16.x.x` to `172.31.x.x`, and `192.168.x.x`
- `100.64.x.x` to `100.127.x.x`
- IPv6 addresses that start with `fc` or `fd`
- IPv6 addresses from `fe80::` to `febf::` that a host name leads to

An IPv6 address that wraps an IPv4 address, such as `64:ff9b::10.0.0.5` or `::10.0.0.5`, follows the rules for the IPv4 address inside it.

URLs in your own config files can point at local and private addresses. This includes host names that lead to a private address.

Bivvy applies the same rules in these cases:

- **Host names.** Before it connects, Bivvy looks up the address a host name leads to and checks that address too. A proxy is a server that makes connections for you, set with a variable such as `HTTPS_PROXY`. When a proxy is set, the proxy looks up the host name again, so Bivvy's check cannot stop a server that changes its answer. With a proxy set, Bivvy refuses a host named by a downloaded config if Bivvy cannot look up that host itself.
- **Redirects.** A redirect to a cloud metadata address is always refused. A redirect from a public server to a different host that is local or private is refused, even for a URL in your own config. Redirects to the same host keep working.
- **Git template sources.** Bivvy checks the address before it copies the repository, and git is not allowed to follow redirects. For a git source in your own config, Bivvy checks only the address written in the URL, not the address its host name leads to. For a git source named by a downloaded config, Bivvy also looks up the host name and checks the address it leads to. Bivvy refuses the source if the host name cannot be looked up.

For any git source named by a downloaded config (`https://`, `ssh://`, `git@host:path`, or `git://`), Bivvy locks the connection to the address it checked so git cannot be sent elsewhere if the host name's answer changes after the check:

- For `https://` sources, git connects only to the checked address while still checking the security certificate that proves the server is who it says it is against the original host name. This works on git 2.37 and later and on older git versions.
- For `ssh://` and `git@host:path` sources, SSH connects only to the checked address while still checking the key SSH uses to recognize a server you have connected to before against the original host name. If you set a custom SSH command (`GIT_SSH_COMMAND`, `core.sshCommand`, or `GIT_SSH`), Bivvy keeps your command and adds settings to tell SSH which address to connect to, so custom SSH commands must accept the same `-o` settings as the standard `ssh` program.
- For `git://` sources, git connects only to the checked address while still sending the original host name to the server.

Remaining limits:

- When an HTTP proxy is set through an environment variable such as `HTTPS_PROXY` or `ALL_PROXY`, or through git's `http.proxy` setting (and not bypassed by `NO_PROXY`), the proxy looks up the host name on its own. Bivvy's address lock cannot stop a server that changes its answer behind a proxy.
- If your SSH configuration maps a host name to a different `Hostname`, Bivvy leaves SSH to connect using your SSH configuration instead of overriding that `Hostname`. Custom `Port` and `HostKeyAlias` settings in your SSH configuration are kept.
- If your SSH configuration routes a host through a proxy command that looks up the original host name instead of the address SSH connects to, that proxy looks up the host name on its own.
- For git sources written in your own config files, Bivvy checks only the address written in the URL and does not lock the connection to a looked-up address.

Approve only remote configs you trust.

When `bivvy lint` downloads `template_sources:` URLs, or `extends:` URLs with `--all`, a refused address stops it with exit code `2`, the same as `bivvy run`. It checks the `extends:` URLs in your own config as written, and reports one that names a cloud metadata address as an error with exit code `1`. `bivvy lint` never downloads `scripts:` URLs. It checks each one as written and reports a URL that names a cloud metadata address as an [`invalid-script`](../reference/lint-rules.md#invalid-script) error. With `--all`, it also reports a `scripts:` URL from a downloaded config that names a local or private address.

### Sign in to a private GitHub repository

Bivvy reads your token from the environment variable you name in `token_env`. It never reads it from a file or a login tool. Spaces around the value are ignored, and an empty value counts as missing.

1. Create a GitHub token with read access to the repository's contents.
2. Put the token in the variable named by `token_env`.

If you use the GitHub CLI, this command sets `GITHUB_TOKEN` from your current login:

```bash
export GITHUB_TOKEN="$(gh auth token)"
```

In CI, set the variable from your CI system's secret store.

GitHub file API URLs look like `https://api.github.com/repos/<owner>/<repo>/contents/<path>`. GitHub Enterprise Server URLs work too: `https://<your-host>/api/v3/repos/<owner>/<repo>/contents/<path>`. To use a specific branch or tag, add `?ref=<branch-or-tag>` to the URL.

### Troubleshooting remote files

| Message | What to do |
|---------|------------|
| `Authentication for <url> requires environment variable '<NAME>', which is not set or empty` | Set the token variable before you run Bivvy. |
| `Authentication for <url> has an empty token_env name` or `... must specify a non-empty token_env` | Fill in `token_env` under `auth:`. |
| `Refusing to send auth headers over insecure HTTP: <url>. Use HTTPS instead` | Change the URL to `https://`. |
| `HTTP 401 ...` or `HTTP 403 ... (check that '<NAME>' is valid and has permission to access this repository)` | The token is wrong, expired, or cannot read the repository. |
| `HTTP 404 ... (check that the URL exists and '<NAME>' has access to the repository)` | Check the path. For a private repository, check that the token can see it. |
| `Could not reach <url> and no cached copy is available: ...` | Connect to the network and run the command again. |
| `Could not reach <url> (...); using cached copy, which may be out of date.` | A warning only. Bivvy used the last downloaded copy. |
| `refusing to follow authenticated redirect to a different host or port` or `refusing to follow redirect from HTTPS to insecure HTTP` | The server sent a signed-in request somewhere else. Use the final URL directly. |
| `Extends URL must not reference cloud metadata addresses: <url>` | Point `extends:` at the server that hosts your config. |
| `Extends URL <url> from remote config <parent-url> must not reference localhost or private network addresses` | Ask the owner of the downloaded config to use a public address, or write the URL in your own config if you trust it. |
| `Refusing to connect to <host> for <url>: <host> resolves to the cloud metadata address <address>. Use a different URL` or `... <host> is a cloud metadata service. Use a different URL` | Use the URL of the server that hosts the file. |
| `Refusing to connect to <host> for <url>: the URL comes from remote config <config-url>, and <host> resolves to the local or private network address <address>. Write <url> in your own config if you trust it` or `... and <host> names localhost or a private network. ...` | Ask the owner of the downloaded config to use a public address, or write the URL in your own config if you trust it. |
| `Refusing to connect to <host> for <url>: a redirect from a public host led to <host>, which resolves to the local or private network address <address>. Ask the owner of <url> to remove the redirect, or write the redirect target in your own config if you trust it` | Ask the server's owner to remove the redirect, or write the final URL in your own config. |
| `Refusing to follow redirect from <from> to <to>: redirects must not reach cloud metadata addresses. Ask the owner of <from> to remove the redirect, or use a different URL` | Ask the server's owner to remove the redirect, or use a different URL. |
| `Refusing to follow redirect from <from> to <to>: a public URL must not redirect to localhost or private network addresses. Ask the owner of <from> to remove the redirect, or write <to> in your own config if you trust it` | Ask the server's owner to remove the redirect, or write the final URL in your own config. |

Address refusals start with `Invalid configuration: `. For a template source, `Failed to load remote templates: ` comes before the reason. See [Addresses Bivvy refuses](#addresses-bivvy-refuses).

`bivvy lint` reports bad script keys and URLs, bad `extends:` URLs, auth over plain HTTP, and an empty `token_env` as errors, without downloading anything. `bivvy run` refuses to start on them and exits with code `2`. See [Lint Rules](../reference/lint-rules.md#invalid-script).

### `template_sources:`

`template_sources:` registers additional remote registries that
contribute step templates beyond the built-in registry. Each entry
points to a URL and can set priority, timeout, and authentication.
Bivvy asks you to approve each new `template_sources:` URL before it downloads it. See
[Approve remote URLs](#approve-remote-urls). Templates from registered sources can
be referenced by name from any step's `template:` field; multiple
sources are tried in `priority` order (lower number = higher
priority). See
[Templates: Remote Sources](../templates/remote-sources.md) for the
full schema.

## Basic Structure

```yaml
app_name: "MyApp"

settings:
  defaults:
    output: verbose  # verbose | quiet | silent

steps:
  install_deps:
    command: "npm install"

workflows:
  default:
    steps: [install_deps]
```

## Variable Interpolation

Use `${VAR}` syntax to interpolate values:

```yaml
steps:
  setup:
    command: "echo Setting up ${project_name}"
```

### Resolution Priority

Variables are resolved in this order (highest to lowest):

1. Prompt values from the current run
2. Saved preferences from previous runs
3. User-defined variables (`vars:`)
4. Template inputs (the resolved `inputs:` map for the current step)
5. Environment variables
6. Built-in variables

### Built-in Variables

| Variable | Description |
|----------|-------------|
| `${project_name}` | Directory name of the project |
| `${project_root}` | Absolute path to project root |
| `${bivvy_version}` | Current Bivvy version |
| `${scripts_dir}` | Absolute path to fetched remote scripts (when `scripts:` is configured) |
| `${scripts.<key>}` | Absolute path to a specific remote script declared under `scripts:` |

### User-Defined Variables

Define reusable values, either static strings or shell commands, under
the top-level `vars:` key. See [Variables](variables.md) for details.

```yaml
vars:
  version:
    command: "cat VERSION"

steps:
  tag:
    command: "git tag v${version}"
```

### Environment Variables

Environment variables are available for interpolation:

```yaml
steps:
  deploy:
    command: "deploy --env ${RAILS_ENV}"
```

### Escaping

Use `$${` to escape (outputs literal `${`):

```yaml
steps:
  example:
    command: "echo '$${NOT_INTERPOLATED}'"  # outputs: ${NOT_INTERPOLATED}
```

## Deep Merge Behavior

When multiple config files define the same key:

- **Objects**: Recursively merged (nested keys combined)
- **Arrays**: Replaced entirely (not concatenated)
- **Scalars**: Later value wins

```yaml
# .bivvy/config.yml
steps:
  deps:
    command: "yarn install"
    env:
      NODE_ENV: development

# .bivvy/config.local.yml
steps:
  deps:
    env:
      NODE_ENV: production
      # command is preserved from base
```

## Next Steps

- [Steps Configuration](steps.md)
- [Variables](variables.md)
- [Workflows Configuration](workflows.md)
- [Completed Checks](completed-checks.md)
