# Handoff (updated 2026-12-10)

## State
- Repositories: `PanterSoft-Engineering/TheSourceInstaller` and `PanterSoft-Engineering/tsi-packages` (moved from `PanterSoft/`).
- `main`: `0229c85` (#55). Latest release: v0.16.0.
- Local checkout: still on `chore/make-validate-local` (`a15b4e0`), far behind `origin/main`.
- Full catalogue validation (run 48151095468), built / failed: Linux x86_64 394/4, Linux aarch64 396/3, macOS arm64 388/9, macOS x86_64 385/11. `node` on macOS x86_64 hit the 6 h job limit. Taken before tsi-packages #22 and #23.

## Changed (2026-12-08 to 2026-12-10)
- TheSourceInstaller #45, #47, #49: stalled downloads and git transfers now give up.
- TheSourceInstaller #46: tests for upgrade, rollback, remove, bootstrap, build systems.
- TheSourceInstaller #48: `tsi update` ships `patches/`; the already-applied check works on macOS.
- TheSourceInstaller #51: URLs point at the new organization.
- TheSourceInstaller #52 to #55: self-hosted runners and a release fix (another session).
- tsi-packages #18, #22: package build fixes. #23: declared host dependencies (another session).

## Half-done
- Merged on 2026-12-10: TheSourceInstaller #58 (CMake builds honour a package's own `CPPFLAGS`), tsi-packages #24 (`googletest` builds over an older install). `googletest` needs the release that contains #58.
- Open: TheSourceInstaller #57, submodule bump to tsi-packages `316e903` (not from this session), all checks passed. It does not include #24.

- `googletest` fix verified with both changes on linux/arm64 only (1.15.2, then 1.18.0).
- Closed: TheSourceInstaller #56, superseded by #57.
- Uncommitted in the local checkout: this file, a moved `tsi-packages` pointer, untracked `strip-coauthor-work/` (not from this session).
- Merged branches and worktrees under `~/.cache/tsi-fix18/` are not cleaned up. `~/.cache/tsi-bump23` belongs to the #57 session.

## Known problems
- Failing packages without a fix: `libheif`, `onetbb`, `re2`, `ros2`, `mongodb`, `mysql`. `go` is addressed by tsi-packages #23, not re-validated.
- Documented compiler or upstream limits: `gcc` (macOS), `openblas` (macOS x86_64).
- `PACKAGES_STATUS.md` was not updated: the push in the "Merge status table" job was rejected.
- `build_cmake` reuses an old build directory's CMake cache on `tsi install --force`, so changed flags do not apply until the directory is removed.
- GLib `g_free` macro workaround exists only in `vips`.
- No stall protection for SSH or `git://`; a stalled git clone is not retried.
- CI runners had network failures (rustup, Alpine mirror, GNU FTP); rerun the failed jobs.

## Next steps
1. Merge TheSourceInstaller #57 (its author decides), then bump the submodule to include tsi-packages #24.
2. Confirm that a release newer than v0.16.0 is published.
3. Re-run `validate-all-packages.yml` and compare with the numbers above.
4. Read the logs for `re2` (macOS x86_64) and `onetbb` (macOS arm64).
