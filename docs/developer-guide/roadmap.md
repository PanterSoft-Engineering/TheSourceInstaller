# Position and Roadmap

Where TSI stands against other package managers, and what has to happen before
developers outside the project pick it. Written 2026-12-25. Catalogue numbers come from
`tsi-packages` (`origin/main`, status of 2026-12-20); claims about other tools link their source.

## Verdict

TSI should not compete as a general replacement for Homebrew or Nix. They ship binaries, so
installing takes seconds; TSI compiles, and its catalogue has 405 packages. It can win where the
binary-first tools step back:

| Gap | What others do | What TSI has |
| --- | --- | --- |
| Intel Macs | Homebrew no longer builds bottles for them and expects to drop them in or after September 2027 ([support tiers](https://docs.brew.sh/Support-Tiers)) | A tested platform with a pre-built `tsi` |
| Older Linux without root | Homebrew's tier 1 needs glibc 2.39 or newer; older systems are tier 2 and get Homebrew's own glibc | A static binary, any prefix, links against the system's own glibc |
| 32-bit and unusual CPUs | Homebrew does not run on 32-bit x86, and 32-bit ARM gets no bottles ([Homebrew on Linux](https://docs.brew.sh/Homebrew-on-Linux)) | Pre-built `tsi` for i686, armv6, armv7, riscv64, ppc64le; the packages are untested there |
| A specific older version | Depends on the tool | 3,259 versions of 405 packages, each selectable with `name@version` |

The nearest competitor for this audience is Spack: also source-based, no root needed, with
[lock files and environments](https://spack.readthedocs.io/en/latest/environments.html) and binary
caches. TSI's advantage over it is simplicity: one binary, no Python, JSON definitions. That holds
only while TSI stays simple.

Custom prefixes are not a selling point by themselves: Homebrew now supports them with bottles, as
long as the path is no longer than its default.

## What holds adoption back

Ordered by how early it stops a new user.

| # | Problem | State |
| --- | --- | --- |
| 1 | The license is contradictory: `LICENSE` is PolyForm Noncommercial, the README and `Cargo.toml` say MIT. Under the first, a developer cannot use TSI at work. | Open: owner decision |
| 2 | After the documented install, `tsi install curl` left `curl` off the PATH | Fixed |
| 3 | No supported way to use an installed library in your own project | Fixed: `tsi env`, `tsi run` |
| 4 | No way to see what an install will build before it starts | Fixed: `tsi install --dry-run` |
| 5 | Every machine compiles everything; no binaries are shared, not even inside one team | Open: needs a design decision |
| 6 | One global prefix. Two projects cannot need different versions of a library | Open: needs a design decision |
| 7 | 2,636 of 3,253 archive versions have no checksum. All but 2 packages have one for the newest version | TSI now warns; backfill open |
| 8 | Intel macOS: 261 built, 54 failed, 82 skipped, 8 not supported | Open |
| 9 | `tsi install curl`, the README's first example, builds 15 packages, among them perl, bash and coreutils, even where the system already has them | Open: use suitable system tools for build dependencies |
| 10 | Common developer tools are missing: ripgrep, fd, fzf, bat, gh, neovim, gdb, php, imagemagick | Open |

## Architecture

**Done.** `install`, `upgrade` and `bootstrap` each had their own copy of the resolve, isolate and
build loop, and they had drifted: only `install` checked platform support. All three now go through
`ops/plan.rs`: `plan` decides, `execute` builds. A dry run is `plan` alone, and a binary cache would
hook into `execute` once.

**Next, in this order.** Each step makes the following one possible.

1. **Build identity.** Give every build a hash over its definition, source checksum, patches,
   dependency hashes, platform and toolchain. Today `name-version` identifies a build, so two
   builds with different flags or dependencies look the same. The hash needs a new database field.
2. **Binary cache.** Look up the hash in a directory or on an HTTP server before building. A team
   compiles once in CI and everyone else downloads. Needs signatures, and a way to handle the
   absolute prefix that builds bake into their files.
3. **Project environments.** A project file lists its packages, a lock file pins them, and
   `tsi run` and `tsi env` use that set instead of the global one. With the hash, projects share
   identical builds on disk.

## Roadmap

| Milestone | Contents | Done when |
| --- | --- | --- |
| 1. Trustworthy | License settled, checksums for all versions, Intel macOS repaired | No unverified archive in the catalogue; at least 95 % of supported packages build on all four tested platforms |
| 2. Fast | Build identity, binary cache | A second machine installs `curl` without compiling |
| 3. Per project | Project file, project lock file | Two projects on one machine use different OpenSSL versions |
| 4. Known | Missing developer tools added, comparison page, announcement to Intel Mac and HPC users | First package contributed from outside |

Announce after milestone 1, not before: a first impression with a wrong license or a failing
`install` is hard to repair.
