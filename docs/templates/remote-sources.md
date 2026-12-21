---
title: Remote Template Sources
description: Configuring remote template repositories
---

# Remote Template Sources

Bivvy can fetch templates from remote HTTP sources, allowing teams to share template repositories and keep templates up-to-date automatically.

Bivvy supports two kinds of sources: HTTP sources, which download one YAML file, and Git sources, which copy a repository.

Bivvy asks you to approve each new `template_sources:` URL before it downloads it. Pass `--trust` to approve new URLs without a question. See [Approve remote URLs](../configuration/index.md#approve-remote-urls).

Bivvy refuses template sources whose URL names a cloud metadata address. It also refuses local and private addresses in template sources that come from a downloaded config. See [Addresses Bivvy refuses](../configuration/index.md#addresses-bivvy-refuses).

## HTTP Sources

A `template_sources` entry pulls one or more templates from a URL. The URL must return either a single template YAML document or a YAML list of templates.

```yaml
template_sources:
  - url: https://api.github.com/repos/org/bivvy-config/contents/templates/steps.yml
    auth:
      type: bearer
      token_env: GITHUB_TOKEN
```

### Options

| Option | Description | Default |
|--------|-------------|---------|
| `url` | URL to a template YAML file or list | required |
| `priority` | Source priority when the same template name appears in multiple remotes (lower = higher priority) | `100` |
| `timeout` | Network timeout in seconds for the HTTP fetch | `30` |
| `auth` | Authentication configuration (see below) | optional |

## Git Sources

A Git source copies a repository and reads every `.yml` and `.yaml` file in it as a template. Bivvy treats a URL as a Git source when it starts with `git@`, `ssh://`, or `git://`, or ends in `.git`. Set `type: git` to use Git for any other URL.

```yaml
template_sources:
  - type: git
    url: https://github.com/myorg/bivvy-templates.git
    ref: main
    path: templates/
```

| Option | Description | Default |
|--------|-------------|---------|
| `type` | `git` or `http` | detected from `url` |
| `url` | Repository address. It must start with `https://`, `ssh://`, `git://`, or `git@`, and use forward slashes (`/`), not backslashes (`\`). | required |
| `ref` | Branch or tag to use | the repository's default branch |
| `path` | Folder inside the repository to read templates from | the whole repository |
| `priority` | Same as for HTTP sources | `100` |

Git sources need `git` installed. They use your usual git sign-in, such as SSH keys, and ignore `auth`. Bivvy fetches the latest commit each time it loads templates from the source. Bivvy checks the source's address before it copies the repository, and git does not follow redirects.

For `https://`, `ssh://`, `git@`, and `git://` sources named by a downloaded config, Bivvy locks the connection to the address it checked so git cannot be sent to a local or private address if the host name changes after the check. For `https://`, git still checks the security certificate that proves the server is who it says it is against the original host name, on both git 2.37 and later and older git versions. For `ssh://` and `git@`, SSH still checks the key it uses to recognize a server you have connected to before against the original host name. If you set a custom SSH command (`GIT_SSH_COMMAND`, `core.sshCommand`, or `GIT_SSH`), Bivvy keeps your command and adds settings to tell SSH which address to connect to, so custom SSH commands must accept the same `-o` settings as the standard `ssh` program.

A proxy is a server that makes connections for you, set with a variable such as `HTTPS_PROXY` or `ALL_PROXY`, or with git's `http.proxy` setting. When an HTTP proxy is active (and not bypassed by `NO_PROXY`), the proxy looks up the host name on its own, so Bivvy's check and address lock cannot stop a server that changes its answer behind the proxy. The same applies if your SSH configuration uses a proxy command that looks up the original host name instead of the address SSH connects to, or if your SSH configuration maps the host name to a different `Hostname` (which Bivvy leaves untouched, along with any custom `Port` or `HostKeyAlias`). With a proxy set, Bivvy still refuses a host named by a downloaded config if Bivvy cannot look up that host itself. Git sources written in your own config files are checked only as written and are not locked to a looked-up address. Approve only remote configs you trust. See [Addresses Bivvy refuses](../configuration/index.md#addresses-bivvy-refuses).

## Freshness and Offline Behavior

On every run, Bivvy asks the server whether each HTTP template file has changed since the last download and downloads it again only if it has. There is no time-based cache expiry that can leave a repository on an outdated file:

- If the file has not changed, Bivvy reuses its local copy without downloading it again.
- If the file has changed, Bivvy downloads the new version and uses it on that same run.
- If the server cannot be reached and a local copy exists, Bivvy uses the local copy and prints a warning that it may be out of date.
- If the server cannot be reached and no local copy exists, resolving a template from that source fails with an error.
- If the server answers with an error, such as 401, 403, 404, or 500, the source's templates are not available, even when a local copy exists.
- Files larger than 10 MB are refused.

If a source fails and a step uses a template Bivvy cannot find, Bivvy stops with `Unknown template '<name>'. Remote template source error(s): ...`, followed by the reason each failed source gave.

GitHub file API URLs (`https://api.github.com/repos/<owner>/<repo>/contents/<path>`) return the file's contents directly. GitHub Enterprise Server URLs work too: `https://<your-host>/api/v3/repos/<owner>/<repo>/contents/<path>`. To use a specific branch or tag, add `?ref=<branch-or-tag>` to the URL.

## Authentication

Use `auth` for private sources that require a token. The token is read from the named environment variable at runtime so secrets stay out of config files, cache files, logs, and errors. Authentication requires `https://` URLs and is refused over plain HTTP. If the variable is not set or is empty, the command fails.

| Option | Description | Default |
|--------|-------------|---------|
| `type` | `bearer` or `header` | `bearer` |
| `token_env` | Name of the environment variable that holds the token | required |
| `header` | Header name to send the token in (only for `type: header`) | `X-Auth-Token` |

To set up a GitHub token, see [Sign in to a private GitHub repository](../configuration/index.md#sign-in-to-a-private-github-repository).

### Bearer tokens

```yaml
template_sources:
  - url: https://templates.internal.example.com/index.yml
    auth:
      type: bearer
      token_env: BIVVY_TEMPLATES_TOKEN
```

Bivvy adds an `Authorization: Bearer <token>` header using the value of the `BIVVY_TEMPLATES_TOKEN` environment variable.

### Custom headers

```yaml
template_sources:
  - url: https://templates.internal.example.com/index.yml
    auth:
      type: header
      token_env: BIVVY_TEMPLATES_TOKEN
      header: X-Templates-Auth
```

The named header is sent with the value of the environment variable.

## Source Priority

When the same template name is provided by multiple remote sources, the lower `priority` wins. Local templates always take precedence over remotes regardless of priority:

1. Project-local templates (`.bivvy/templates/`)
2. User-local templates (`~/.bivvy/templates/`)
3. Remote templates (in ascending order of `priority`)
4. Built-in templates

## Example Configuration

```yaml
# .bivvy/config.yml
app_name: "MyApp"

template_sources:
  # Internal company templates - checked first
  - url: https://api.github.com/repos/myorg/bivvy-config/contents/templates/index.yml
    priority: 10
    timeout: 15
    auth:
      type: bearer
      token_env: COMPANY_TEMPLATES_TOKEN

  # Public template registry - fallback
  - url: https://registry.example.com/bivvy/templates.yml
    priority: 100

steps:
  deps:
    template: company-deps   # resolved from one of the remote sources above
```

## See Also

- [Templates overview](./index.md)
- [Cache management](../commands/cache.md)
- [Remote configs and scripts](../configuration/index.md#extends)
