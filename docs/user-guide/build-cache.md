# Build Cache

TSI compiles from source. With a build cache, each package is compiled once and every other
machine, user or CI job that shares the cache directory gets the finished files.

## Turn it on

Point TSI at a directory, for example a network folder. In `tsi.toml` in the TSI prefix:

```toml
cache_dir = "/mnt/team/tsi-cache"
```

Or for a single command or a CI job:

```bash
TSI_CACHE_DIR=/mnt/team/tsi-cache tsi install curl
```

A relative `cache_dir` starts at the TSI prefix. An empty `TSI_CACHE_DIR=` turns the cache off for one command. There is no cache by default.

`tsi install`, `tsi upgrade` and `tsi bootstrap` look in the cache before they build, and add
what they build. `tsi install --force` always builds, and replaces the cached copy.

## When a cached build is used

A build is only reused when everything that decides its result is the same:

- the package definition: version, flags, commands, environment, patches
- the checksum of its source
- the builds of all its dependencies
- the **TSI prefix path**, because programs contain absolute paths
- operating system, system libraries and C/C++ compiler versions, and those of Rust, Go and Fortran
  if the package definition uses them
- compiler settings in your environment, such as `CFLAGS`, `CPATH` or `MAKEFLAGS` (the number of
  parallel jobs does not count)

So machines that share a cache need TSI at the same path, for example `/opt/tsi`, and the same OS
release and compiler. `manifest.json` beside each cached build lists these inputs; compare two of
them to see why a build was not reused.

## What is not cached

TSI prints `Not cached` with the reason when a package

- has no source checksum (or, for git, no fixed commit), or depends on a package without one
- uses a library that belongs to a package it does not declare as a dependency, or depends on such
  a package. Builds do not search there, so this means its definition names a fixed path
- uses a library of the machine that no declared package installs, for example one from Homebrew or apt.
  Another machine may not have it
- was built against, or with a compiler (gcc, clang, binutils), installed by an older TSI, which did not record build identities.
  Reinstall that dependency with `tsi install --force <package>`

## Different CPUs

The identity contains the CPU architecture, not the model. TSI's package definitions must therefore
not tune for the machine that builds them (`-march=native`). If a cached program stops with
`Illegal instruction` on an older CPU, rebuild it there without the cache
(`TSI_CACHE_DIR= tsi install --force <package>`) and
[report it](https://github.com/PanterSoft-Engineering/tsi-packages/issues): its definition is wrong.

## Who may write to it

**Whoever can write to the cache directory decides what gets installed from it.** Cached builds carry
a checksum against damage, not a signature. Share a cache only among people and machines that trust
each other: let CI write, and give everyone else read access.
Without write access TSI uses the cache and quietly adds nothing.

TSI never deletes from the cache. Every entry is one directory under `v1/`; delete any you no
longer need.
