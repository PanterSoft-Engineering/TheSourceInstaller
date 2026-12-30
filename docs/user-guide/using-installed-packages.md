# Using Installed Packages in Your Projects

Packages live in their own prefix (`~/.tsi/install`), where compilers and build tools do not look
by themselves. Two commands connect them.

## One command: `tsi run`

```bash
tsi install zlib cmake
tsi run cmake -B build
tsi run cmake --build build
```

`tsi run` starts the command with the installed programs, headers and libraries available, and
exits with the command's own exit status. Options for `tsi` itself go before the command:
`tsi run --prefix /opt/tsi make`.

## A whole shell session: `tsi env`

```bash
eval "$(tsi env)"        # sh, bash, zsh
tsi env | source         # fish
```

This sets, keeping any values you already have:

| Variable | Used by |
| --- | --- |
| `PATH` | your shell |
| `PKG_CONFIG_PATH` | `pkg-config`, Meson, many `configure` scripts |
| `CMAKE_PREFIX_PATH` | CMake's `find_package` |
| `CPPFLAGS`, `LDFLAGS` | `configure` and Makefiles |

`LDFLAGS` records the library directory in what you link, so your program finds its libraries when
it runs. `LD_LIBRARY_PATH` is left alone on purpose: it would also change which libraries your
system's own programs load.

On Windows, `tsi env` works only with `--json`; use `tsi run` there.

For editors and scripts, `tsi env --json` prints the same variables as a JSON object.

## In CI

```bash
tsi install --locked               # exactly the versions in ./tsi.lock
tsi run make test
```

## Before a long build

```bash
tsi install --dry-run ffmpeg       # what would be built, in order
```
