---
title: bivvy cache
description: Manage cached templates
---

# bivvy cache

Manage the template cache used for [remote template sources](../templates/remote-sources.md).

## Subcommands

### `bivvy cache list`

List all cached template entries.

```bash
bivvy cache list
```

```bash
bivvy cache list --verbose
```

```bash
bivvy cache list --json
```

### `bivvy cache clear`

Clear the template cache. This command asks before it removes anything:

```bash
bivvy cache clear
```

This command clears the cache without asking:

```bash
bivvy cache clear --force  # or -f
```

This command removes only expired entries:

```bash
bivvy cache clear --expired
```

Templates downloaded from HTTP sources never expire, because Bivvy checks them for changes on every run. `bivvy cache clear --expired` does not remove them. Use `bivvy cache clear` to remove them.

### `bivvy cache stats`

Show cache statistics.

```bash
bivvy cache stats
```

This prints a summary like this:

```
Cache Statistics:

  Total entries: 5
  Fresh: 5
  Expired: 0
  Total size: 12847 bytes
  Location: /Users/you/.cache/bivvy/templates
```

## Cache Location

The template cache is stored in:

- **macOS**: `~/Library/Caches/bivvy/templates/`
- **Linux**: `~/.cache/bivvy/templates/`
- **Windows**: `%LOCALAPPDATA%\bivvy\templates\`

On Linux, Bivvy uses `$XDG_CACHE_HOME/bivvy/templates/` instead when `XDG_CACHE_HOME` is set.

## Remote Configs and Scripts

`bivvy cache` does not manage files downloaded for `extends:` and `scripts:`. Bivvy checks those for changes on every run, so you rarely need to clear them. To remove them, delete these folders:

- **macOS**: `~/Library/Caches/bivvy/remote-configs/` and `~/Library/Caches/bivvy/remote-scripts/`
- **Linux**: `~/.cache/bivvy/remote-configs/` and `~/.cache/bivvy/remote-scripts/`
- **Windows**: `%LOCALAPPDATA%\bivvy\remote-configs\` and `%LOCALAPPDATA%\bivvy\remote-scripts\`

## See Also

- [Remote Template Sources](../templates/remote-sources.md)
- [Configuration](../configuration/index.md)
