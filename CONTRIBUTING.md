# Contributing to TSI

## Where things go

| You want to | Go to |
| --- | --- |
| Add or fix a package | [tsi-packages](https://github.com/PanterSoft-Engineering/tsi-packages): one JSON file per package |
| Report that a package does not build | An issue here, with the file from `tsi doctor --report` |
| Change the `tsi` program | This repository |

For a larger change, open an issue first so we can agree on the approach. The
[roadmap](docs/developer-guide/roadmap.md) says what we are aiming for.

## Working on `tsi`

You need a current stable [Rust](https://rustup.rs/).

```bash
git clone --recurse-submodules https://github.com/PanterSoft-Engineering/TheSourceInstaller.git
cd TheSourceInstaller
make dev        # debug build
make check      # formatting, lints, tests: what CI checks first
```

Try your build without touching your own installation:

```bash
export TSI_PREFIX=/tmp/tsi-dev
cargo run -- update --local tsi-packages/packages
cargo run -- install zlib
```

[Architecture](docs/developer-guide/architecture.md) explains how the code is laid out,
[Testing](docs/developer-guide/testing.md) how to write a test.

## Pull requests

- Branch from `main`, and keep one topic per pull request.
- A bug fix comes with a test that fails without it.
- A new command or option comes with its entry in `docs/reference/cli-reference.md` and in both
  files under `completions/`.
- A new dependency needs a reason in the pull request, and its license.
- CI for outside contributors starts after a maintainer approves the run.
