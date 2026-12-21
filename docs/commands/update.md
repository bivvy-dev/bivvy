---
title: bivvy update
description: Check for and install updates
---

# bivvy update

Check for new versions and install updates.

## Usage

Check for updates and install if a newer version is available:

```bash
bivvy update
```

Check for a new version without installing:

```bash
bivvy update --check
```

## Flags

| Flag | Description |
|------|-------------|
| `--check` | Check for updates without installing |
| `--enable-auto-update` | Enable automatic background updates |
| `--disable-auto-update` | Disable automatic background updates |

## What `bivvy update` Shows

When you run `bivvy update`, it prints:

- Your current Bivvy version
- The detected install method (`curl`, `homebrew`, `cargo`, `gem`, `pip`, `manual`, or `unknown`)
- Whether automatic background updates apply to that install method and are enabled in config
- Whether a newer version is available

If your install method cannot update itself (for example, a manual download or local source build), `bivvy update` prints the exact command to run instead.

## Examples

Check for updates and install if available:

```bash
bivvy update
```

Check for a new version without installing:

```bash
bivvy update --check
```

Turn off automatic updates:

```bash
bivvy update --disable-auto-update
```

Turn automatic updates back on:

```bash
bivvy update --enable-auto-update
```

## Automatic Background Updates

By default, Bivvy updates itself automatically in the background for supported install methods. When a new version is released, it is installed silently and takes effect on your next run.

### How It Works

1. After a command finishes, Bivvy checks for a newer release in the background.
2. If a newer version is available, it runs the update command for the method you used to install Bivvy.
3. On your next run, you use the new version.

### Install Method Behavior

Both `bivvy update` and background auto-updates use the update command that matches how Bivvy was installed:

| Install method | What happens |
|---------------|--------------|
| **curl** (`~/.local/bin` or `BIVVY_INSTALL_DIR`) | Re-runs the curl installer (`curl -fsSL https://bivvy.dev/install \| sh`) into the same directory |
| **Homebrew** | Runs `brew install --force https://raw.githubusercontent.com/bivvy-dev/bivvy/main/dist/homebrew/bivvy.rb` |
| **Cargo** | Runs `cargo install bivvy --force` |
| **gem** | Runs `gem update bivvy` |
| **pip** | Runs `<env>/bin/python -m pip install --upgrade bivvy` in virtual environments (or `pip install --upgrade bivvy` otherwise) |
| **Manual / Unknown** | Does not auto-update; `bivvy update` prints the command to update manually |

### When Auto-Update Is Skipped

Background updates are skipped when:

- Running in CI (detected via `CI`, `GITHUB_ACTIONS`, and similar variables)
- Running in non-interactive mode (`--non-interactive`)
- Auto-update is disabled in config
- `BIVVY_NO_UPDATE_CHECK` is set to any value other than empty, `0`, or `false` (this turns off background update checks, update notices, and automatic updates)
- The install method does not support automatic updates (`manual` or `unknown`)
- A background update is already in progress

### Disabling Auto-Update

Disable automatic background updates:

```bash
bivvy update --disable-auto-update
```

Or disable them in `~/.bivvy/config.yml`:

```yaml
settings:
  auto_update: false
```

You can still update on demand with `bivvy update` when automatic updates are disabled.

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `BIVVY_NO_UPDATE_CHECK` | unset | Set to any value other than empty, `0`, or `false` to disable background update checks, update notices, and automatic updates |
| `BIVVY_UPDATE_URL` | GitHub releases latest URL | Override the primary URL used to check the latest Bivvy version |
| `BIVVY_UPDATE_FALLBACK_URL` | crates.io API URL (when `BIVVY_UPDATE_URL` is unset) | Optional secondary URL tried when `BIVVY_UPDATE_URL` fails |
| `BIVVY_UPDATE_TIMEOUT_MS` | `10000` | Request timeout in milliseconds for version checks |
| `BIVVY_INSTALL_SCRIPT_URL` | `https://bivvy.dev/install` | Override the installer script URL used when updating curl installs |

## See Also

- [Settings](../configuration/settings.md) - `auto_update` setting reference
