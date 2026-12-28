---
title: CLI Reference
description: Bivvy command-line interface reference
---

# CLI Reference

Bivvy provides the following commands:

| Command | Description |
|---------|-------------|
| [`bivvy run`](./run.md) | Run setup workflow |
| [`bivvy cancel`](./cancel.md) | Stop an active locked run |
| [`bivvy init`](./init.md) | Initialize configuration |
| [`bivvy add`](./add.md) | Add a template step to configuration |
| [`bivvy templates`](./templates.md) | List available templates |
| [`bivvy status`](./status.md) | Show current status |
| [`bivvy list`](./list.md) | List steps and workflows |
| [`bivvy last`](./last.md) | Show last run info |
| [`bivvy history`](./history.md) | Show execution history |
| [`bivvy lint`](./lint.md) | Validate configuration |
| [`bivvy config`](./config.md) | Show configuration |
| [`bivvy cache`](./cache.md) | Manage template cache |
| [`bivvy feedback`](./feedback.md) | Capture feedback |
| [`bivvy update`](./update.md) | Check for and install updates |
| [`bivvy completions`](./completions.md) | Generate shell completions |
| [`bivvy snapshot`](./snapshot.md) | Manage change check snapshots |
| [`bivvy schema`](./schema.md) | Print JSON Schema for config validation |

## Global Flags

These flags work with all commands:

| Flag | Short | Description |
|------|-------|-------------|
| `--help` | `-h` | Show help |
| `--version` | `-V` | Show version |
| `--verbose` | `-v` | Verbose output. With `bivvy run`, also shows why each step runs |
| `--quiet` | `-q` | Minimal output |
| `--no-color` | | Disable colors |
| `--config` | `-c` | Path to config file |
| `--project` | `-p` | Project root path |
| `--debug` | | Enable debug logging |
| `--trust` | | Approve new remote config, script, and template source URLs without prompting, and remember them |

## Output Modes

Bivvy supports three output modes:

- **Normal** (default): Standard output with progress indicators
- **Verbose** (`-v`): Detailed output with timestamps and debug info
- **Quiet** (`-q`): Minimal output, errors only

## Exit Codes

| Code | Meaning |
|------|---------|
| 0 | Success |
| 1 | Step execution failure or command error |
| 2 | Configuration error (missing, malformed, or invalid) |
| 3 | Project folder could not be found or read |
| 5 | Template error |
| 6 | One or more steps were blocked and could not run |
| 10 | Unexpected internal error |
| 130 | Interrupted (Ctrl+C) or cancelled with `bivvy cancel` |
