---
title: Secret Masking
description: Configuring automatic secret masking in Bivvy output
---

# Secret Masking

Bivvy automatically masks secret values to prevent accidental exposure. Whenever the
**name** of an environment variable, a variable in `vars`, or a prompt looks like a
secret, Bivvy hides its **value** in the output it shows and the files it saves.

## Built-in Patterns

By default, Bivvy treats a value as a secret when its
name matches any of the following case-insensitive patterns. The
`*` placeholder represents zero or more characters (including an
optional underscore separator).

| Pattern name | Matches names like (case-insensitive) |
|---|---|
| `api_key` | `API_KEY`, `APIKEY`, `GITHUB_API_KEY`, `MY_APIKEY` |
| `secret` | `SECRET`, `SECRET_KEY`, `AWS_SECRET`, `MY_APP_SECRET` |
| `token` | `TOKEN`, `ACCESS_TOKEN`, `AUTH_TOKEN`, `GITHUB_TOKEN` |
| `password` | `PASSWORD`, `PASSWD`, `DB_PASSWORD`, `MYSQL_PWD` |
| `credential` | `CREDENTIAL`, `VENDOR_CREDENTIAL` |
| `private_key` | `PRIVATE_KEY`, `SSH_PRIVATE_KEY` |
| `connection_string` | `CONNECTION_STRING`, `DATABASE_URL`, `*_DATABASE_URL` |

Match is on the variable **name** only. Bivvy does not inspect the
value or attempt entropy analysis. Each pattern matches case-
insensitively, with an optional underscore between any prefix and
the keyword (so both `API_KEY` and `APIKEY` match).

## Custom Secret Patterns

Add additional names to treat as secrets via
`settings.secret_env`:

```yaml
settings:
  secret_env:
    - MY_CUSTOM_SECRET
    - INTERNAL_API_TOKEN
    - VENDOR_CREDENTIALS
```

Custom entries are matched as **exact names**, with no wildcards, globs,
or substring matching. `MY_CUSTOM_SECRET` matches only the literal
variable named `MY_CUSTOM_SECRET`. To match a family of names, add
each one explicitly or rely on the built-in patterns above.

## How Masking Works

When a step runs, Bivvy looks at every environment variable the step gets: from
your config, from an `env_file`, and from your shell. It also looks at your `vars`,
your answers to `prompts`, and the `inputs` of templates. If a name matches, Bivvy
replaces its value with `***` wherever it appears:

```
Setting DATABASE_URL=***
Running migration with API_KEY=***
```

The error of a failed `after` command and the reports sent with
`bivvy feedback` show `[REDACTED]` instead.

If a secret has several lines, such as a private key, Bivvy also masks each line
of 8 or more characters on its own.

`PWD` and `OLDPWD` are not masked, because they hold folder names.

## Where Secrets Are Masked

- The output of a step, while it runs and in the error shown when it fails
- Suggested fixes and the question Bivvy asks before it runs one. The real
  command still runs.
- Commands shown by `--dry-run`
- Checks and preconditions, which show the command from your config with the names of its
  variables, such as `curl -H ${api_token}`
- The [event log](../guides/event-log.md)
- The output of a tool's [`install_command`](requirements.md#let-bivvy-install-your-tool), and the question about it
- The `--json` report

## What Is Not Masked

- What a fix command prints in your terminal. It is not saved in the event log.
- Lines shorter than 8 characters, when a secret with several lines is printed
  one line at a time.
- Files that your commands write.

## Tokens for Remote Files

Bivvy keeps the tokens it uses for `extends:`, `scripts:`, and `template_sources:` out of its own messages. Steps can still see the token variable, so a step that prints it would show its value. Give the variable a name that matches a built-in pattern, such as one ending in `_TOKEN`, or add it to `settings.secret_env`:

```yaml
settings:
  secret_env:
    - GH_PAT
```

## Sensitive Steps

For steps that handle particularly sensitive data, you can mark them
as sensitive to receive additional protection. See the
[Sensitive Steps](steps.md#sensitive-steps) section of the steps
configuration page.
