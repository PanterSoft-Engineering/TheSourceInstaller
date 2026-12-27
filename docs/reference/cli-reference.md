# CLI Reference

Complete reference for all TSI commands and options.

## Global Options

All commands support:

- `--help`, `-h` - Show help
- `--version`, `-V` - Show version

Many commands support:

- `--prefix PATH` - Use custom installation prefix (default: `~/.tsi` on Unix, `%USERPROFILE%\.tsi` on Windows)

### Prefix Resolution

Without `--prefix`, TSI picks its prefix in this order:

1. The `TSI_PREFIX` environment variable.
2. The directory the running binary is installed in, when it is `<prefix>/bin/tsi` and
   `<prefix>` is a TSI prefix (it holds a `.tsi-prefix` marker file). System directories
   such as `/`, `/usr`, `/usr/local`, `/opt` and your home directory are never used, so a
   distro-packaged `/usr/bin/tsi` does not make `/usr` the prefix.
3. `prefix = "/some/dir"` in `/etc/tsi.conf` (TOML), for distro packages.
4. `~/.tsi` (`%USERPROFILE%\.tsi` on Windows).

## Output Streams

All human-facing progress and diagnostics go to **stderr**. Machine-readable output
(`--json`, `tsi env`, and the package list of `tsi install --dry-run`) goes to **stdout**, so `tsi list --json > packages.json`
captures only clean JSON even when TSI is chatty.

## Commands

### Install

Install a package from source.

```bash
tsi install <package-name> [options]
tsi install <package-name>@<version> [options]
```

**Options:**

- `--force` - Force reinstall even if already installed
- `--prefix PATH` - Installation prefix
- `--verbose` - Show full build output (default: compact, one line per step like Homebrew)
- `--dry-run` - Print the packages that would be built, in order, and change nothing
- `--locked [PATH]` - Install exactly the versions in a lock file (default: `./tsi.lock`); see [Lock](#lock)

**Examples:**

```bash
tsi install zlib
tsi install curl@8.7.1
tsi install --prefix /opt/tsi cmake
tsi install --verbose curl   # full configure/make output
tsi install --locked         # reproduce the installs recorded in ./tsi.lock
```

With `--locked`, no package names are given. Each lock entry's `url` and `sha256` are
compared with the current package definition before anything is built. If any entry
mismatches, or its definition or version is missing, all mismatches are listed and the
command fails without building. Entries already installed at the locked version are
skipped; the rest are installed in dependency order. Entries without a `sha256` produce
a warning.

### Lock

Write a lock file describing every installed package.

```bash
tsi lock [--output PATH] [--prefix PATH]
```

**Options:**

- `--output PATH` - Where to write the lock file (default: `./tsi.lock`)
- `--prefix PATH` - Installation prefix

The file is TOML with a header (`lock_version = 1`, `tsi_version`) and one `[[package]]`
table per package, sorted by name so it diffs cleanly. Each entry has `name`, `version`,
`source_type`, `url`, `rev` (git sources: commit, tag or branch), `sha256` (when the
definition has one) and `dependencies`. Source data comes from the package definition
of the installed version.

```bash
tsi lock
tsi lock --output ci/tsi.lock
```

### Uninstall

Remove an installed package. `tsi remove` is the same command.

```bash
tsi uninstall <package> [package...] [options]
```

By default TSI refuses to remove a package that other installed packages depend on,
since doing so leaves them with missing libraries and headers. Remove the dependents
first, or override with `--force`.

**Options:**

- `--force` - Remove even if other installed packages depend on it
- `--prefix PATH` - Installation prefix

**Examples:**

```bash
tsi uninstall zlib
tsi uninstall curl openssl
tsi uninstall --force zlib     # even though curl needs it
```

Exits non-zero if any named package was refused or failed, so scripts can't mistake a
partial uninstall for a clean one. Packages that were simply not installed are a warning,
not a failure.

### Rollback

Restore the previously installed version of a package after an upgrade.

```bash
tsi rollback <package> [options]
```

`tsi upgrade` keeps the files of the version it replaced (unlinked) instead of deleting
them. Rollback unlinks the current version and links the previous one; the version you
rolled back from becomes the new previous, so running it twice undoes itself. Only one
previous version is kept: a further upgrade deletes the oldest. `tsi uninstall` removes
both. Errors if the package has no previous version.

**Options:**

- `--prefix PATH` - Installation prefix

**Examples:**

```bash
tsi upgrade curl
tsi rollback curl
```

### Self-uninstall

Uninstall TSI itself. (Up to version 0.18 this command was called `tsi remove`.) Removes what TSI created in the prefix (binary, completions, package definitions, sources, builds, package database, and all installed packages); the prefix directory itself is removed only if nothing else is left in it. System directories such as `/usr` are refused outright. You will be asked to confirm unless `--yes` is used.

```bash
tsi self-uninstall [options]
```

**Options:**

- `--prefix PATH` - Installation prefix to remove (default: see [Prefix Resolution](#prefix-resolution))
- `--yes` - Skip confirmation prompt

**Examples:**

```bash
tsi self-uninstall                     # Interactive: prompts for confirmation
tsi self-uninstall --prefix /opt/tsi   # Remove custom prefix
tsi self-uninstall --yes               # Non-interactive (e.g. scripts)
```

### Upgrade

Upgrade installed packages to latest versions.

```bash
tsi upgrade [package...] [options]
```

**Options:**

- `--prefix PATH` - Installation prefix
- `--verbose` - Show full build output (default: compact)

**Examples:**

```bash
tsi upgrade              # Upgrade all
tsi upgrade curl zlib     # Upgrade specific packages
tsi upgrade --verbose     # Full build output when upgrading
```

### List

List installed packages.

```bash
tsi list [options]
```

**Options:**

- `--json` - Emit the installed set as JSON on stdout (for scripts and CI)
- `--prefix PATH` - Installation prefix

**Examples:**

```bash
tsi list
tsi list --json | jq -r '.[].name'
tsi list --json | jq -r '.[] | select(.dependencies | index("zlib")) | .name'
```

Each JSON record carries `name`, `version`, `install_path`, `installed_at` (Unix seconds),
and `dependencies`.

### Self-Update

Update the TSI binary itself to the latest version.

```bash
tsi self-update [options]
```

TSI first tries to download a pre-built binary for your platform from the latest GitHub
release. If none exists, it fetches the source and builds it with `cargo build --release`,
which needs Rust/cargo installed. The running binary is then replaced.

The pre-built download is verified against the release's `SHA256SUMS` file before anything
is replaced; releases without that file, or with a mismatching or missing entry, are refused.

**Options:**

- `--repo URL` - Git repository to build from when no pre-built binary exists (default: `https://github.com/PanterSoft-Engineering/TheSourceInstaller`)
- `--branch NAME` - Branch to build from (default: `main`)
- `--prefix PATH` - Installation prefix

**Examples:**

```bash
tsi self-update
tsi self-update --branch develop
tsi self-update --repo https://github.com/you/tsi.git --branch my-fix
```

### Search

Search available packages.

```bash
tsi search <query> [options]
```

**Options:**

- `--json` - Emit `name`, `version` and `description` of each match as JSON on stdout
- `--prefix PATH` - Installation prefix

**Examples:**

```bash
tsi search curl
tsi search ssl
```

### Info

Show detailed package information including available versions.

```bash
tsi info <package-name> [options]
tsi info <package-name>@<version> [options]
```

**Options:**

- `--json` - Emit the details, including all `versions`, as JSON on stdout
- `--prefix PATH` - Installation prefix

**Examples:**

```bash
tsi info curl
tsi info zlib@1.3.1
```

### Env

Print the variables that let your own builds use the installed packages, as `export` lines. See
[Using Installed Packages](../user-guide/using-installed-packages.md).

```bash
eval "$(tsi env)"
```

**Options:**

- `--json` - Emit the variables as a JSON object
- `--prefix PATH` - Installation prefix

### Run

Run one command with those variables set. Exits with the command's exit status.

```bash
tsi run [--prefix PATH] <command> [arguments...]
```

### Update

Fetch the latest package definitions from the repository.

```bash
tsi update [options]
```

**Options:**

- `--repo URL` - Git repository URL
- `--local PATH` - Local directory path
- `--prefix PATH` - Installation prefix

**Examples:**

```bash
tsi update
tsi update --repo https://github.com/user/packages.git
tsi update --local ./packages
```

### Self-Update

Update the TSI binary itself. TSI first checks the latest GitHub release and stops if the running version is already up to date. Otherwise it downloads the pre-built binary for this platform from that release, and builds from source (needs git or a GitHub URL, plus cargo) only if there is none.

```bash
tsi self-update [options]
```

**Options:**

- `--repo URL` - Repository to update from (default: `https://github.com/PanterSoft-Engineering/TheSourceInstaller`); used for the release check, the pre-built binary and the source build
- `--branch NAME` - Branch to build from source (default: `main`)
- `--force` - Update even if the running version is the latest release
- `--prefix PATH` - Installation prefix

### Doctor

Check your system for potential problems.

```bash
tsi doctor [options]
```

**Options:**

- `--prefix PATH` - Installation prefix
- `--report [PATH]` - Write a support report to PATH (default `./tsi-report-<timestamp>.txt`) and print its path

**Examples:**

```bash
tsi doctor
tsi doctor --report
tsi doctor --report ~/tsi-report.txt
```

The report contains the TSI version, OS/architecture, prefix, config, the check results above, installed packages with versions, and the last 200 lines of the build log of each package whose last build failed (kept in `<prefix>/logs/<package>.log`, removed again after a successful build). Your home directory is replaced by `~` and URL credentials (`user:pass@`) are removed, but please skim it before sharing.

Doctor checks for:

- C compiler (gcc/clang/cc)
- make
- Package definitions
- Install prefix writability
- git (for some packages)

### Bootstrap

Install or repair the TSI bootstrap toolchain: the core packages TSI needs, installed
from the package definitions in the prefix. Packages that are already installed are
skipped, and the command reports when the toolchain is already complete.

```bash
tsi bootstrap [options]
```

**Options:**

- `--prefix PATH` - Installation prefix
- `--verbose` - Show full build output (default: compact, one line per step)

**Examples:**

```bash
tsi bootstrap
tsi bootstrap --verbose
```

Requires package definitions in the prefix — run `tsi update` first.

### UI

A btop-style terminal workspace for browsing, installing and maintaining packages.

```bash
tsi ui [options]
```

**Options:**

- `--prefix PATH` - Installation prefix

Requires an interactive terminal (fails fast if stdout is not a TTY) and package
definitions in the prefix — run `tsi update` first.

**Tabs**

| Tab | Contents |
| --- | --- |
| `1` Packages | Filterable package list with a details panel |
| `2` System | Prefix, package counts, upgradable count, `d` runs `tsi doctor` |
| `3` TSI | Maintenance actions: update definitions, self-update, bootstrap, remove TSI |

**Keybindings** (press `?` inside the UI for this list):

| Key | Action |
| --- | --- |
| `1`/`2`/`3` | Switch tab |
| `Up`/`Down`, `j`/`k` | Move selection |
| `PageUp`/`PageDown` | Move selection by 10 (scrolls the log pane when it is open) |
| `Home`/`g`, `End`/`G` | Jump to first/last |
| `Tab` | Cycle view (All / Installed / Available) |
| `/` | Filter packages by name or description |
| `Space` | Mark/unmark the package for a batch action |
| `i` | Install — the selected package, or every marked one |
| `r` | Remove — the selected package, or every marked one |
| `u` | Upgrade — the selected package, or every marked one |
| `y`/`n` | Confirm/cancel the pending action |
| `Esc` | Clear marks, then filter; closes a finished log pane |
| `?` | Toggle help |
| `q` | Quit (confirms first if an operation is running) |

**Operations**

Actions run as `tsi` subprocesses whose output streams into a log pane inside the UI —
the display never leaves the TUI. One runs at a time; a batch queues the rest and the
footer shows how many are waiting. The pane title shows a spinner while running and
`✔ done` / `✖ failed (exit N)` afterwards; scroll it with `PageUp`/`PageDown` and close
it with `Esc`.

When an operation finishes, the installed-package database *and* the package definitions
are reloaded, so a `tsi update` run from the TSI tab shows up in the list immediately.
The cursor stays on the package it was on, not on the index it happened to occupy.

**Removals that would break something**

The details panel lists `required by:` for an installed package. Pressing `r` on such a
package prompts with what the removal breaks — `Remove zlib 1.3 — breaks curl, git.
Force? y/N` — in the warning color, and only passes `--force` once you confirm.

Marking a whole dependency chain and pressing `r` needs no forcing: the batch is ordered
so dependents are removed before the packages they depend on. Only dependents left
installed outside the batch require a forced removal.

## Exit Codes

- `0` - Success
- `1` - Error (e.g., package not found, build failure)

## Environment Variables

TSI respects:

- `HOME` / `USERPROFILE` - For default prefix resolution
- `PATH` - For finding build tools
