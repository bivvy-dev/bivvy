---
title: Remote Template Sources
description: Configuring remote template repositories
---

# Remote Template Sources

Bivvy can fetch templates from remote HTTP sources, allowing teams to share template repositories and keep templates up-to-date automatically.

> Bivvy currently fetches remote templates over HTTP only. Git-based fetching is not yet supported, so the source URL must point at a YAML payload served over HTTP/HTTPS.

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

## Freshness and Offline Behavior

On every run, Bivvy asks the server whether each remote template file has changed since the last download and downloads it again only if it has. There is no time-based cache expiry that can leave a repository on an outdated file:

- If the file has not changed, Bivvy reuses its local copy without downloading it again.
- If the file has changed, Bivvy downloads the new version and uses it on that same run.
- If the server cannot be reached and a local copy exists, Bivvy uses the local copy and prints a warning that it may be out of date.
- If the server cannot be reached and no local copy exists, resolving a template from that source fails with an error.

GitHub file API URLs (`https://api.github.com/repos/<owner>/<repo>/contents/<path>`) return the file's contents directly.

## Authentication

Use `auth` for private sources that require a token. The token is read from the named environment variable at runtime so secrets stay out of config files, cache files, logs, and errors. Authentication requires `https://` URLs and is refused over plain HTTP.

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
