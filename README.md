<p align="center">
  <img src="docs/assets/logo.svg" alt="TSI logo" width="80" height="80">
</p>

<h1 align="center">TSI · The Source Installer</h1>

<p align="center">
  Build any package from source, with its dependencies, on any system.<br>
  <a href="https://pantersoft-engineering.github.io/TheSourceInstaller/">Documentation</a> ·
  <a href="https://github.com/PanterSoft-Engineering/TheSourceInstaller/releases/latest">Releases</a>
</p>

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/PanterSoft-Engineering/TheSourceInstaller/main/tsi-bootstrap.sh | sh
```

Then open a new terminal. Run the same command again to update.

## Use

```bash
tsi install curl      # build and install a package with its dependencies
tsi search ssl        # find packages
tsi list              # see what's installed
tsi upgrade           # upgrade everything
tsi ui                # browse and manage packages interactively
```

## Why TSI

- **One static binary:** package builds are tested on Linux x86_64 and macOS arm64 ([status](tsi-packages/PACKAGES_STATUS.md)); other Unix-likes are expected to work but untested; Windows is experimental.
- **Everything from source:** any version, built into its own prefix, never touching the system.
- **Nothing to set up:** downloads and unpacking are built in; you only need a C compiler and `make`.

<sub>[MIT License](LICENSE)</sub>
