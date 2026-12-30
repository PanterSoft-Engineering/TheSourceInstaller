# TheSourceInstaller (TSI): working on the code

`tsi` is a package manager that builds from source: one static Rust binary for Linux, macOS and Windows. The packages
themselves are JSON files in another repository, `tsi-packages`, included here as a submodule.

## Check
- `make check` before every pull request: format, clippy, tests. The tests need no network and no compiler.
- Clippy sees only the code of the system it runs on. Changes to `src/platform/` or behind `cfg(...)` are proven by CI,
  which checks Linux, macOS and Windows. Pull requests skip the macOS binaries and their tests; for a change to macOS code
  start CI by hand on the branch: `gh workflow run ci.yml --ref <branch>`.
- Real source builds: `docker/` and the e2e stage in CI. One package: `make validate PKGS="zlib"`. Never start a run over
  the whole catalogue on your own machine: hours, and tens of gigabytes.
- Try a build without touching an installed TSI: `TSI_PREFIX=<temporary folder> cargo run -- ...`.

## Releases: a push to `main` publishes
- Every push to `main` that touches code, tests, scripts, `docker/`, workflows or the `tsi-packages` pointer releases the
  next minor version once CI is green. Documentation alone does not.
- So: work on a branch, open a pull request, and never merge or push to `main` without the maintainer's word.
- The version comes from the git tags, not from `Cargo.toml`.

## Where things are
- `src/cli/`: one file per command. `src/core/`: packages, resolver, database. `src/ops/`: download, build, install.
  `src/platform/`: per operating system. More: `docs/developer-guide/architecture.md`.
- Tests: `docs/developer-guide/testing.md` says which file covers what and how to write one.
- A package is wrong or missing: fix it in `tsi-packages`, not here. Then move the submodule pointer in a pull request of
  its own, after the package change is on that repository's `main`.

## Traps
- `completions/tsi.bash` and `completions/tsi.zsh` are written by hand. A new command or option also goes there and into
  `docs/reference/cli-reference.md`.
- Text for people goes to stderr. stdout is for `--json`, which scripts read.
- `Cargo.lock` is ignored by git: every machine resolves dependencies anew, so a check can turn red without a code change.
- The workflows of this public repository also run on self-hosted machines. No step may change such a machine (install
  packages, `sudo`), and pull requests from forks stay on GitHub's own runners.
- Bootstrap (`tsi-bootstrap.sh`) must work in a plain POSIX `sh`, with only what a bare system has.

## Git
- Branch from `main`. Maintainers collect small finished branches locally in one `integration/<name>` and open one pull
  request for them: one CI run instead of many. From outside: one topic per
  pull request.
- Messages in English. A bug fix brings a test that fails without it.
