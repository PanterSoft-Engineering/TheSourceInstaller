use crate::core::package::Package;
use crate::ops::view;
use crate::ui;
use anyhow::{Context, Result};
use console;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::Duration;

static BUILD_LOG: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Where the log of a failed build of `name` is kept: `<prefix>/logs/<name>.log`.
/// The file exists only while the package's last build failed.
pub fn log_path(prefix: &Path, name: &str) -> PathBuf {
    prefix.join("logs").join(format!("{}.log", name))
}

/// Start capturing failed-step output for a build into `path` (best effort).
pub fn begin_log(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::remove_file(path);
    if let Ok(mut g) = BUILD_LOG.lock() {
        *g = Some(path.to_path_buf());
    }
}

/// Finish the build log: a successful build removes it, a failed one keeps it.
pub fn end_log(path: &Path, error: Option<&anyhow::Error>) {
    if let Ok(mut g) = BUILD_LOG.lock() {
        *g = None;
    }
    match error {
        None => {
            let _ = std::fs::remove_file(path);
        }
        Some(e) => append_log(path, &format!("\nBuild failed: {:#}\n", e)),
    }
}

fn append_log(path: &Path, text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(text.as_bytes());
    }
}

fn log_step_output(step: &str, stdout: &[u8], stderr_lines: &[String]) {
    let path = match BUILD_LOG.lock() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    if let Some(path) = path {
        let mut text = format!("=== step failed: {} ===\n", step);
        text.push_str(&String::from_utf8_lossy(stdout));
        for l in stderr_lines {
            text.push_str(l);
            text.push('\n');
        }
        append_log(&path, &text);
    }
}

pub fn build(
    pkg: &Package,
    source_dir: &Path,
    build_dir: &Path,
    install_dir: &Path,
    prefix: &Path,
    isolated: bool,
    verbose: bool,
) -> Result<()> {
    std::fs::create_dir_all(build_dir).context("Create build dir")?;
    std::fs::create_dir_all(install_dir).context("Create install dir")?;

    let deps = &view::dir(prefix, &pkg.name, &pkg.version);
    let env = build_env_with_package(prefix, pkg, isolated);
    let env_ref: &[(String, String)] = &env;

    for patch in &pkg.patches {
        let patch_path = resolve_patch_path(patch, source_dir, prefix);
        if !patch_path.exists() {
            anyhow::bail!(
                "Patch file not found: {} (resolved to {}). \
                 Place it under <prefix>/patches/ or use an absolute path.",
                patch,
                patch_path.display()
            );
        }
        let patch_str = patch_path.to_string_lossy().to_string();
        // The fetched tree is cached, so after a failed build it is already
        // patched. A reverse dry run that succeeds means the patch is applied.
        // `-f` matters: without it, Apple's patch answers "Ignore -R?" with yes and
        // reports success on an unpatched tree.
        let already_applied = Command::new("patch")
            .args(["-p1", "-R", "-f", "--dry-run", "-i", &patch_str])
            .current_dir(source_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if already_applied {
            ui::output::detail(format!("Patch already applied: {}", patch));
            continue;
        }
        let step_name = format!("patch -p1 -i {}", patch_str);
        let mut cmd = Command::new("patch");
        cmd.args(["-p1", "-i", &patch_str])
            .current_dir(source_dir)
            .stdin(Stdio::null());
        run_cmd(&mut cmd, env_ref, &step_name, verbose)?;
    }

    check_build_system_present(pkg, source_dir)?;

    let install_path = install_dir.to_string_lossy();

    match pkg.build_system.as_str() {
        "autotools" => {
            build_autotools(pkg, source_dir, build_dir, install_dir, deps, &env, verbose)?
        }
        "cmake" => build_cmake(pkg, source_dir, build_dir, install_dir, deps, &env, verbose)?,
        "meson" => build_meson(pkg, source_dir, build_dir, install_dir, deps, &env, verbose)?,
        "make" => build_make(pkg, source_dir, build_dir, install_dir, deps, &env, verbose)?,
        "custom" => build_custom(pkg, source_dir, deps, &install_path, &env, verbose)?,
        // Handled before any of this in ops::install; reaching build() means a
        // caller bypassed that, so say so rather than silently doing nothing.
        "meta" => anyhow::bail!("Metapackage {} has nothing to build", pkg.name),
        _ => anyhow::bail!("Unknown build system: {}", pkg.build_system),
    }
    Ok(())
}

/// The file each build system needs to find in the source tree, and what a
/// project that ships it instead usually means.
const BUILD_SYSTEM_MARKERS: &[(&str, &[&str])] = &[
    ("cmake", &["CMakeLists.txt"]),
    ("meson", &["meson.build"]),
    ("autotools", &["configure"]),
    ("make", &["Makefile", "makefile", "GNUmakefile"]),
];

/// Files that identify a build system a package did *not* declare, so the error
/// can name the likely correct one instead of only saying what is missing.
const FOREIGN_MARKERS: &[(&str, &str)] = &[
    ("CMakeLists.txt", "cmake"),
    ("meson.build", "meson"),
    ("configure", "autotools"),
    ("configure.ac", "autotools (run its autogen.sh first)"),
    ("SConstruct", "SCons, which TSI has no build system for"),
    ("BUILD.bazel", "Bazel, which TSI has no build system for"),
    (
        "setup.py",
        "Python packaging, best driven from build_commands",
    ),
];

/// Fails early when the declared build system is not actually in the source tree.
///
/// Without this the build system's own error surfaces instead, which describes
/// a missing file rather than a wrong package definition -- mongodb declared
/// `cmake` while shipping only a `SConstruct`, and said so as a CMake usage
/// error a hundred lines into the output.
fn check_build_system_present(pkg: &Package, source_dir: &Path) -> Result<()> {
    let Some((_, markers)) = BUILD_SYSTEM_MARKERS
        .iter()
        .find(|(name, _)| *name == pkg.build_system)
    else {
        // "custom" (and anything unknown, which the dispatch below rejects)
        // has no marker to look for.
        return Ok(());
    };

    if markers.iter().any(|m| source_dir.join(m).exists()) {
        return Ok(());
    }

    let found: Vec<String> = FOREIGN_MARKERS
        .iter()
        .filter(|(file, _)| source_dir.join(file).exists())
        .map(|(file, system)| format!("{} ({})", file, system))
        .collect();

    let hint = if found.is_empty() {
        String::new()
    } else {
        format!(" The source tree does contain: {}.", found.join(", "))
    };

    anyhow::bail!(
        "{} declares build_system \"{}\", but none of {:?} exists in {}.{}",
        pkg.name,
        pkg.build_system,
        markers,
        source_dir.display(),
        hint
    );
}

fn expand_build_vars(value: &str, install_prefix: &str) -> String {
    // `mut` is only exercised inside the macOS cfg block below.
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut s = value.replace("$TSI_INSTALL_DIR", install_prefix);
    #[cfg(target_os = "macos")]
    {
        if s.contains("$MACOSX_SDK") {
            if let Some(sdk) = cached_macosx_sdk_path() {
                s = s.replace("$MACOSX_SDK", &sdk);
            }
        }
    }
    s
}

/// Path from `xcrun --sdk macosx --show-sdk-path` (Apple headers, e.g. uuid/uuid.h with uuid_string_t).
#[cfg(target_os = "macos")]
fn macosx_sdk_path() -> Option<String> {
    for bin in ["/usr/bin/xcrun", "xcrun"] {
        let Ok(out) = std::process::Command::new(bin)
            .args(["--sdk", "macosx", "--show-sdk-path"])
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let Ok(path) = String::from_utf8(out.stdout) else {
            continue;
        };
        let path = path.trim().to_string();
        if !path.is_empty() {
            return Some(path);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn macosx_sdk_path_fallback() -> Option<String> {
    if let Ok(root) = std::env::var("SDKROOT") {
        let p = Path::new(&root);
        if p.join("usr/include/uuid/uuid.h").is_file() {
            return Some(root);
        }
    }
    let candidates = [
        "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk",
        "/Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk",
    ];
    for c in candidates {
        let p = Path::new(c);
        if p.join("usr/include/uuid/uuid.h").is_file() {
            return Some(c.to_string());
        }
    }
    None
}

/// `macosx_sdk_path()`/`macosx_sdk_path_fallback()` shell out / probe the filesystem; memoize
/// the result so repeated lookups (once per `$MACOSX_SDK` expansion, plus the SDKROOT pin) only
/// pay that cost once per process.
#[cfg(target_os = "macos")]
static MACOSX_SDK_PATH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
fn cached_macosx_sdk_path() -> Option<String> {
    MACOSX_SDK_PATH
        .get_or_init(|| macosx_sdk_path().or_else(macosx_sdk_path_fallback))
        .clone()
}

fn resolve_patch_path(patch: &str, source_dir: &Path, prefix: &Path) -> PathBuf {
    let p = Path::new(patch);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let under_source = source_dir.join(p);
    if under_source.exists() {
        return under_source;
    }
    let under_prefix = prefix.join("patches").join(p);
    if under_prefix.exists() {
        return under_prefix;
    }
    p.to_path_buf()
}

/// The environment of every build step of `pkg`.
pub(crate) fn build_env_with_package(
    prefix: &Path,
    pkg: &Package,
    isolated: bool,
) -> Vec<(String, String)> {
    let deps = view::dir(prefix, &pkg.name, &pkg.version);
    let mut env = build_env_base(prefix, &deps, isolated);
    let deps = deps.to_string_lossy();
    for (k, v) in &pkg.env {
        env.push((k.clone(), expand_build_vars(v, &deps)));
    }
    env
}

/// The entries of a search path, without those of the shared prefix: a user who
/// works with installed packages has it in PATH, and a build must not see it.
fn without_shared(path: &str, prefix: &Path) -> String {
    let shared = prefix.join("install");
    let real = shared.canonicalize().unwrap_or_else(|_| shared.clone());
    let entries = std::env::split_paths(path).filter(|entry| {
        !entry.starts_with(&shared) && !entry.canonicalize().is_ok_and(|e| e.starts_with(&real))
    });
    // Entries that came out of a search path can be joined to one again.
    std::env::join_paths(entries)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `deps` is the package's view: the only installed packages its build may find.
fn build_env_base(prefix: &Path, deps: &Path, isolated: bool) -> Vec<(String, String)> {
    let lib = deps.join("lib");
    let include = deps.join("include");
    let pkgconfig = lib.join("pkgconfig");
    let tools = view::tools(prefix, isolated);

    let path_sep = if cfg!(windows) { ";" } else { ":" };

    let base_path = if isolated {
        if cfg!(windows) {
            String::new()
        } else {
            "/bin".to_string()
        }
    } else {
        without_shared(&std::env::var("PATH").unwrap_or_default(), prefix)
    };

    let new_path = std::iter::once(deps)
        .chain(tools.iter().map(PathBuf::as_path))
        .map(|dir| dir.join("bin").to_string_lossy().into_owned())
        .chain((!base_path.is_empty()).then_some(base_path))
        .collect::<Vec<_>>()
        .join(path_sep);
    // The runtime of an installed gcc, which nobody declares.
    let runtimes: Vec<PathBuf> = tools
        .iter()
        .map(|dir| dir.join("lib"))
        .filter(|lib| std::fs::read_dir(lib).is_ok_and(|mut d| d.next().is_some()))
        .collect();
    // Only for programs that run during the build: nothing is linked from there.
    let search: Vec<PathBuf> = std::iter::once(lib.clone())
        .chain(tools.iter().map(|dir| view::runtime(dir)))
        .collect();
    let search = search
        .iter()
        .map(|dir| dir.to_string_lossy())
        .collect::<Vec<_>>()
        .join(path_sep);
    let mut ldflags = default_ldflags(&lib);
    if !cfg!(windows) {
        for runtime in &runtimes {
            ldflags.push_str(&format!(" -Wl,-rpath,{}", runtime.display()));
        }
    }

    let mut env = vec![
        ("PATH".to_string(), new_path),
        (
            "PKG_CONFIG_PATH".to_string(),
            pkgconfig.to_string_lossy().to_string(),
        ),
        (
            "CMAKE_PREFIX_PATH".to_string(),
            deps.to_string_lossy().to_string(),
        ),
        ("CPPFLAGS".to_string(), default_cppflags(&include)),
        ("LDFLAGS".to_string(), ldflags),
    ];

    // macOS: the fallback path, not DYLD_LIBRARY_PATH. DYLD_LIBRARY_PATH is searched
    // *before* a library's recorded install path, so every host program a build runs
    // (Homebrew's python, msgfmt, ...) picked up the prefix's same-named libraries
    // instead of its own and died on missing symbols -- python's pyexpat on the
    // prefix's older libexpat, msgfmt on glib's stub libintl. The fallback is only
    // consulted when a library is not where its install name says, which is the case
    // this is here for. Setting it replaces dyld's default fallback, so that goes
    // back on the end.
    #[cfg(target_os = "macos")]
    env.push((
        "DYLD_FALLBACK_LIBRARY_PATH".to_string(),
        format!("{search}:/usr/local/lib:/usr/lib"),
    ));
    #[cfg(not(target_os = "macos"))]
    env.push(("LD_LIBRARY_PATH".to_string(), search));

    // Some Python-based build tools (e.g. meson installed via `setup.py install`)
    // end up as a single `.egg` without standalone `dist-info`/`egg-info` directories.
    // The generated wrapper uses `importlib.metadata`, which requires that the *egg file*
    // itself is present on `sys.path` (via PYTHONPATH), not just the containing directory.
    let py_paths: Vec<String> = std::fs::read_dir(&lib)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("python"))
        .filter_map(|entry| std::fs::read_dir(entry.path().join("site-packages")).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "egg"))
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if !py_paths.is_empty() {
        let existing = std::env::var("PYTHONPATH").unwrap_or_default();
        let new_py_path = if existing.is_empty() {
            py_paths.join(path_sep)
        } else {
            format!("{}{}{}", py_paths.join(path_sep), path_sep, existing)
        };
        env.push(("PYTHONPATH".to_string(), new_py_path));
    }

    // Isolated builds prepend GNU coreutils (including `ar`/`ranlib`) before `/usr/bin`.
    // On Darwin, GNU ar archives often break Apple `ld` (e.g. "archive member '/' not a mach-o file").
    // Use `xcrun --find` to locate the Xcode-blessed Apple ar/ranlib regardless of Xcode install path.
    if crate::platform::os_name() == "darwin" {
        env.push(("AR".to_string(), xcrun_find("ar")));
        env.push(("RANLIB".to_string(), xcrun_find("ranlib")));
    }

    // Pin the SDK explicitly so header/lib lookup is deterministic across shells; clang's
    // default search then orders libc++ headers before SDK C headers (see augment_cppflags).
    #[cfg(target_os = "macos")]
    if std::env::var_os("SDKROOT").is_none() {
        if let Some(sdk) = cached_macosx_sdk_path() {
            env.push(("SDKROOT".to_string(), sdk));
        }
    }
    env
}

/// Locate an Apple toolchain tool via `xcrun --find`, falling back to `/usr/bin/<tool>`.
/// Only compiled on macOS.
#[cfg(target_os = "macos")]
fn xcrun_find(tool: &str) -> String {
    std::process::Command::new("xcrun")
        .args(["--find", tool])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| format!("/usr/bin/{}", tool))
}

/// On non-macOS platforms this path is never reached (the darwin guard above prevents it),
/// but we need a stub so the call site compiles on all targets.
#[cfg(not(target_os = "macos"))]
fn xcrun_find(tool: &str) -> String {
    format!("/usr/bin/{}", tool)
}

/// Short label for a build command; cuts on a character boundary.
fn command_step_name(expanded: &str) -> String {
    if expanded.len() <= 60 {
        expanded.to_string()
    } else {
        let head: String = expanded.chars().take(50).collect();
        format!("sh -c \"{}...\"", head)
    }
}

fn run_cmd(
    cmd: &mut Command,
    env: &[(String, String)],
    step_name: &str,
    verbose: bool,
) -> Result<()> {
    for (k, v) in env {
        cmd.env(k, v);
    }
    if verbose {
        ui::output::build_step(step_name);
        let status = cmd.status().context("Execute command")?;
        if !status.success() {
            anyhow::bail!("Command failed with exit code: {:?}", status.code());
        }
        return Ok(());
    }
    ui::output::build_step(step_name);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().context("Execute command")?;

    let is_tty = console::Term::stderr().features().is_attended();
    let (stderr_tx, stderr_rx) = mpsc::channel::<Option<String>>();

    let stdout_handle = child.stdout.take().map(|stdout| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = BufReader::new(stdout).read_to_end(&mut buf);
            buf
        })
    });

    let stderr_handle = child.stderr.take().map(|stderr| {
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines() {
                if stderr_tx.send(Some(line.unwrap_or_default())).is_err() {
                    break;
                }
            }
            let _ = stderr_tx.send(None);
        })
    });

    let spinner_msg = format!("Running {}...", step_name);
    let spinner = if is_tty {
        Some(ui::progress::create_spinner(&spinner_msg))
    } else {
        None
    };

    let mut stderr_lines: Vec<String> = Vec::new();

    loop {
        match stderr_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Some(line)) => {
                let _ = writeln!(io::stderr(), "{}", line);
                stderr_lines.push(line);
            }
            Ok(None) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(ref pb) = spinner {
                    pb.tick();
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    if let Some(ref pb) = spinner {
        pb.finish_and_clear();
    }

    let status = child.wait().context("Wait for command")?;
    let stdout_buf = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let _ = stderr_handle.and_then(|h| h.join().ok());

    if !status.success() {
        let mut h = io::stderr().lock();
        log_step_output(step_name, &stdout_buf, &stderr_lines);
        let _ = h.write_all(&stdout_buf);
        for line in &stderr_lines {
            let _ = writeln!(h, "{}", line);
        }
        let _ = h.flush();
        anyhow::bail!("Command failed with exit code: {:?}", status.code());
    }
    Ok(())
}

/// Overrides passed to `make` for an autotools package.
///
/// An autotools package gets its `--prefix` from configure, so `make_args` here
/// are never about where to install -- they are overrides for variables the
/// Makefile assigns itself, which command-line arguments beat and nothing else
/// does. readline needs one: configure leaves `SHLIB_LIBS` empty, so its shared
/// library links no termcap library and every dependent dies on an undefined
/// `UP`.
///
/// `$TSI_INSTALL_DIR` expands to the package's view here, matching
/// `configure_args` in the same build system -- an autotools package never has
/// to name its own install directory, because configure was already told it.
fn autotools_make_args(pkg: &Package, deps_prefix: &str) -> Vec<String> {
    pkg.make_args
        .iter()
        .map(|a| expand_build_vars(a, deps_prefix))
        .collect()
}

fn build_autotools(
    pkg: &Package,
    source_dir: &Path,
    _build_dir: &Path,
    install_dir: &Path,
    deps_prefix: &Path,
    env: &[(String, String)],
    verbose: bool,
) -> Result<()> {
    let env_ref: &[(String, String)] = env;

    let prefix = install_dir.to_string_lossy();
    let deps_prefix_str = deps_prefix.to_string_lossy();
    let mut configure_args = vec!["--prefix".to_string(), prefix.to_string()];
    configure_args.extend(
        pkg.configure_args
            .iter()
            .map(|a| expand_build_vars(a, deps_prefix_str.as_ref())),
    );

    run_cmd(
        Command::new("./configure")
            .args(&configure_args)
            .current_dir(source_dir)
            .env("TSI_INSTALL_DIR", prefix.as_ref()),
        env_ref,
        "./configure",
        verbose,
    )?;

    let make_args = autotools_make_args(pkg, deps_prefix_str.as_ref());

    let jobs = build_jobs().to_string();
    run_cmd(
        Command::new("make")
            .arg(format!("-j{}", jobs))
            .args(&make_args)
            .current_dir(source_dir),
        env_ref,
        &format!("make -j{}", jobs),
        verbose,
    )?;
    run_cmd(
        Command::new("make")
            .args(["install"])
            .args(&make_args)
            .current_dir(source_dir),
        env_ref,
        "make install",
        verbose,
    )?;
    Ok(())
}

/// How many build jobs to run at once.
///
/// `TSI_JOBS` overrides it; `TSI_JOBS=1` forces a serial build, which is the
/// first thing to try when a parallel build fails or its output is interleaved
/// beyond reading. Anything unparseable or zero falls back to the CPU count.
fn build_jobs() -> usize {
    if let Ok(v) = std::env::var("TSI_JOBS") {
        if let Ok(n) = v.trim().parse::<usize>() {
            if n > 0 {
                return n;
            }
        }
        log::warn!("Ignoring invalid TSI_JOBS={:?}", v);
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// The default `LDFLAGS` TSI hands every build.
///
/// `-L` alone only resolves libraries at *link* time. TSI installs to a prefix
/// no dynamic loader searches, so without an RPATH the result links cleanly and
/// then fails to load: cjson's libcjson_utils could not find libcjson, its own
/// sibling in the same package. Recording the prefix's shared lib directory
/// makes what TSI builds runnable without LD_LIBRARY_PATH.
pub(crate) fn default_ldflags(lib: &Path) -> String {
    if cfg!(windows) {
        // No RPATH concept; the loader uses PATH and the binary's directory.
        format!("-L{}", lib.display())
    } else {
        format!("-L{} -Wl,-rpath,{}", lib.display(), lib.display())
    }
}

/// The default `CPPFLAGS` TSI hands every build.
///
/// On macOS the prefix is passed with `-idirafter`, not `-I`: prefix headers
/// must not shadow SDK ones (git's `archive.h`, prefix `uuid/uuid.h` vs Apple's
/// `uuid_string_t` for Cocoa). Injecting `-isystem $SDK/usr/include` instead
/// breaks C++ builds, because it puts C headers ahead of libc++'s wrappers
/// ("<cstdlib> tried including <stdlib.h> but didn't find libc++'s <stdlib.h>").
///
/// This is only TSI's *default*. A package that sets `CPPFLAGS` itself replaces
/// it outright and is taken at its word, which it previously could not be:
/// every CPPFLAGS value was rewritten to `-idirafter` on the way to the
/// compiler, including the package's own. That mattered because `-idirafter`
/// is unopposable -- given both `-idirafter DIR` and `-I DIR`, clang keeps the
/// lowest-priority position for DIR *whichever order they appear in*, so a
/// package asking for prefix headers first could never get them. PostgreSQL's
/// psql compiled against Apple's libedit `<readline/readline.h>` while linking
/// the prefix's GNU readline, and failed on undeclared `append_history`.
fn default_cppflags(include: &Path) -> String {
    if cfg!(target_os = "macos") {
        format!("-idirafter {}", include.display())
    } else {
        format!("-I{}", include.display())
    }
}

/// CMake ignores CPPFLAGS; mirror it into CFLAGS/CXXFLAGS so prefix headers are
/// found (leveldb -> snappy.h, grpc -> openssl headers). Later entries win, as
/// they do for the child process: a package's own value follows TSI's default.
fn mirror_cppflags(env: &mut Vec<(String, String)>) {
    let cpp = env
        .iter()
        .rfind(|(k, _)| k == "CPPFLAGS")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    if cpp.is_empty() {
        return;
    }
    for key in ["CFLAGS", "CXXFLAGS"] {
        if let Some(e) = env.iter_mut().rfind(|(k, _)| k == key) {
            e.1 = format!("{} {}", e.1, cpp);
        } else {
            env.push((key.to_string(), cpp.clone()));
        }
    }
}

/// Keep CMake's own search away from Homebrew on macOS.
///
/// CMake looks into Homebrew's prefix by default. libheif took libtiff from
/// there, which put `-I/opt/homebrew/include` ahead of TSI's `-idirafter`
/// prefix: it compiled against Homebrew's newer png.h, linked TSI's libpng and
/// failed on undefined symbols. Whether a package builds must not depend on
/// what Homebrew has installed. A package's own cmake_args come later and win.
fn cmake_ignore_homebrew(deps_prefix: &Path) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let ignored: Vec<&str> = ["/opt/homebrew", "/usr/local"]
        .into_iter()
        .filter(|p| Path::new(p) != deps_prefix)
        .collect();
    Some(format!("-DCMAKE_IGNORE_PREFIX_PATH={}", ignored.join(";")))
}

fn build_cmake(
    pkg: &Package,
    source_dir: &Path,
    build_dir: &Path,
    install_dir: &Path,
    deps_prefix: &Path,
    env: &[(String, String)],
    verbose: bool,
) -> Result<()> {
    let mut env = env.to_vec();
    mirror_cppflags(&mut env);
    let env_ref: &[(String, String)] = &env;
    let prefix = install_dir.to_string_lossy();
    let deps_prefix_str = deps_prefix.to_string_lossy();
    let mut cmake_args = vec![
        "-DCMAKE_INSTALL_PREFIX=".to_string() + &prefix,
        // CMake 4.x rejects projects that only declare an ancient minimum; allow configuring.
        "-DCMAKE_POLICY_VERSION_MINIMUM=3.5".to_string(),
        "-S".to_string(),
        source_dir.to_string_lossy().to_string(),
        "-B".to_string(),
        build_dir.to_string_lossy().to_string(),
    ];
    cmake_args.extend(cmake_ignore_homebrew(deps_prefix));
    cmake_args.extend(
        pkg.cmake_args
            .iter()
            .map(|a| expand_build_vars(a, deps_prefix_str.as_ref())),
    );

    run_cmd(
        Command::new("cmake").args(&cmake_args),
        env_ref,
        "cmake",
        verbose,
    )?;
    run_cmd(
        Command::new("cmake").args([
            "--build",
            build_dir.to_string_lossy().as_ref(),
            "--parallel",
            &build_jobs().to_string(),
        ]),
        env_ref,
        "cmake --build",
        verbose,
    )?;
    run_cmd(
        Command::new("cmake").args(["--install", build_dir.to_string_lossy().as_ref()]),
        env_ref,
        "cmake --install",
        verbose,
    )?;
    Ok(())
}

/// The `meson setup` arguments TSI always supplies.
///
/// `--libdir lib` matters. Left to itself meson picks the host's convention --
/// on Debian and Ubuntu that is the multiarch `lib/x86_64-linux-gnu` -- and
/// TSI's prefix has exactly one lib directory, which is what PKG_CONFIG_PATH,
/// the `-L` and the recorded rpath all name. pixman installed its pixman-1.pc
/// into the multiarch path, so cairo could not find pixman at all and tried to
/// download it as a subproject instead.
///
/// A package's own configure_args are appended after these, so it can still
/// override any of them.
fn meson_setup_args(build_dir: &Path, source_dir: &Path, prefix: &str) -> Vec<String> {
    vec![
        "setup".to_string(),
        build_dir.to_string_lossy().into_owned(),
        source_dir.to_string_lossy().into_owned(),
        "--prefix".to_string(),
        prefix.to_string(),
        "--libdir".to_string(),
        "lib".to_string(),
    ]
}

/// Without `--jobs`, ninja takes every core and `TSI_JOBS` has no effect; on a small machine it
/// runs out of memory.
fn meson_compile_args(build_dir: &Path, jobs: usize) -> Vec<String> {
    vec![
        "compile".to_string(),
        "-C".to_string(),
        build_dir.to_string_lossy().into_owned(),
        "--jobs".to_string(),
        jobs.to_string(),
    ]
}

fn build_meson(
    pkg: &Package,
    source_dir: &Path,
    build_dir: &Path,
    install_dir: &Path,
    deps_prefix: &Path,
    env: &[(String, String)],
    verbose: bool,
) -> Result<()> {
    let env_ref: &[(String, String)] = env;
    let prefix = install_dir.to_string_lossy();
    let deps_prefix_str = deps_prefix.to_string_lossy();
    let mut setup_args = meson_setup_args(build_dir, source_dir, prefix.as_ref());
    setup_args.extend(
        pkg.configure_args
            .iter()
            .chain(pkg.meson_args.iter())
            .map(|a| expand_build_vars(a, deps_prefix_str.as_ref())),
    );
    run_cmd(
        Command::new("meson").args(&setup_args),
        env_ref,
        "meson setup",
        verbose,
    )?;
    run_cmd(
        Command::new("meson").args(meson_compile_args(build_dir, build_jobs())),
        env_ref,
        "meson compile",
        verbose,
    )?;
    run_cmd(
        Command::new("meson").args(["install", "-C", build_dir.to_string_lossy().as_ref()]),
        env_ref,
        "meson install",
        verbose,
    )?;
    Ok(())
}

/// `make` command-line arguments for a package: its own `make_args` with build
/// variables expanded, plus TSI's own `PREFIX=`.
///
/// The expansion is not optional. Passed through raw, `make` treats the leading
/// `$T` of `$TSI_INSTALL_DIR` as an (empty) make variable and the argument
/// silently becomes `prefix=SI_INSTALL_DIR` -- which is how libcap's install
/// step ended up writing man pages to a relative junk path.
fn make_args_with_prefix(pkg: &Package, prefix: &str) -> Vec<String> {
    let mut args: Vec<String> = pkg
        .make_args
        .iter()
        .map(|a| expand_build_vars(a, prefix))
        .collect();
    args.push(format!("PREFIX={}", prefix));
    args
}

fn build_make(
    pkg: &Package,
    source_dir: &Path,
    _build_dir: &Path,
    install_dir: &Path,
    _deps_prefix: &Path,
    env: &[(String, String)],
    verbose: bool,
) -> Result<()> {
    let env_ref: &[(String, String)] = env;

    let prefix = install_dir.to_string_lossy();
    let mut make_args = make_args_with_prefix(pkg, prefix.as_ref());

    // Promote AR and RANLIB from the build environment into make command-line arguments.
    // Make's file-level variable assignments (e.g. `AR=ar` in bzip2's Makefile) take
    // precedence over environment variables, but command-line arguments always win.
    for var in ["AR", "RANLIB", "CC", "CXX"] {
        if let Some((_, val)) = env_ref.iter().find(|(k, _)| k == var) {
            if !make_args
                .iter()
                .any(|a| a.starts_with(&format!("{}=", var)))
            {
                make_args.push(format!("{}={}", var, val));
            }
        }
    }

    run_cmd(
        Command::new("make")
            .args(&make_args)
            .current_dir(source_dir)
            .env("TSI_INSTALL_DIR", prefix.as_ref()),
        env_ref,
        "make",
        verbose,
    )?;
    run_cmd(
        Command::new("make")
            .args(["install"])
            .args(&make_args)
            .current_dir(source_dir)
            .env("TSI_INSTALL_DIR", prefix.as_ref()),
        env_ref,
        "make install",
        verbose,
    )?;
    Ok(())
}

fn build_custom(
    pkg: &Package,
    source_dir: &Path,
    _deps_prefix: &Path,
    install_path: &str,
    env: &[(String, String)],
    verbose: bool,
) -> Result<()> {
    let env_ref: &[(String, String)] = env;

    let shell = if cfg!(windows) { "cmd" } else { "sh" };
    let flag = if cfg!(windows) { "/C" } else { "-c" };
    for cmd_str in &pkg.build_commands {
        let expanded = expand_build_vars(cmd_str, install_path);
        let step_name = command_step_name(&expanded);
        let mut cmd = Command::new(shell);
        cmd.arg(flag)
            .arg(&expanded)
            .current_dir(source_dir)
            .env("TSI_INSTALL_DIR", install_path);
        run_cmd(&mut cmd, env_ref, &step_name, verbose)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    #[test]
    fn cmake_does_not_search_homebrew() {
        assert_eq!(
            cmake_ignore_homebrew(Path::new("/p/install")).unwrap(),
            "-DCMAKE_IGNORE_PREFIX_PATH=/opt/homebrew;/usr/local"
        );
        // A TSI prefix that is one of them must stay searchable.
        assert_eq!(
            cmake_ignore_homebrew(Path::new("/usr/local")).unwrap(),
            "-DCMAKE_IGNORE_PREFIX_PATH=/opt/homebrew"
        );
    }

    #[test]
    fn step_name_does_not_split_multibyte_chars() {
        let cmd = format!("{}{}", "a".repeat(49), "é".repeat(20));
        let name = super::command_step_name(&cmd);
        assert!(name.starts_with("sh -c \""));
    }

    use super::*;

    #[test]
    fn default_ldflags_record_an_rpath_off_windows() {
        let flags = default_ldflags(Path::new("/p/lib"));
        assert!(flags.contains("-L/p/lib"), "{flags}");
        if cfg!(windows) {
            assert!(!flags.contains("rpath"), "{flags}");
        } else {
            // Without this the build links but the result cannot load: TSI
            // installs to a prefix no dynamic loader searches by default.
            assert!(flags.contains("-Wl,-rpath,/p/lib"), "{flags}");
        }
    }

    #[test]
    fn a_package_ldflags_replaces_the_default_including_the_rpath() {
        let json = r#"{
            "name": "p",
            "version": "1",
            "source": { "type": "tarball", "url": "https://example.com/x.tar.gz" },
            "build_system": "make",
            "env": { "LDFLAGS": "-L$TSI_INSTALL_DIR/lib -lcustom" }
        }"#;
        let pkg = crate::core::package::parse_package_file(json)
            .unwrap()
            .remove(0);
        let env = build_env_with_package(Path::new("/p"), &pkg, false);
        let effective = env
            .iter()
            .rfind(|(k, _)| k == "LDFLAGS")
            .map(|(_, v)| v.clone())
            .unwrap();
        // Documented merge semantics: a package's env value replaces the
        // default outright. Overriding LDFLAGS therefore drops the rpath, which
        // is worth knowing when a package needs to set it.
        let view = view::dir(Path::new("/p"), "p", "1");
        assert_eq!(effective, format!("-L{}/lib -lcustom", view.display()));
    }

    /// `TSI_JOBS` is process-global, so these assertions share one test rather
    /// than racing each other across threads.
    #[test]
    fn tsi_jobs_overrides_the_cpu_count_and_rejects_nonsense() {
        let restore = std::env::var("TSI_JOBS").ok();

        std::env::set_var("TSI_JOBS", "3");
        assert_eq!(build_jobs(), 3);

        // Forcing serial is the documented way to debug a parallel build.
        std::env::set_var("TSI_JOBS", "1");
        assert_eq!(build_jobs(), 1);

        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        for bad in ["0", "-2", "many", ""] {
            std::env::set_var("TSI_JOBS", bad);
            assert_eq!(build_jobs(), cpus, "TSI_JOBS={bad:?} should fall back");
        }

        std::env::remove_var("TSI_JOBS");
        assert_eq!(build_jobs(), cpus);
        assert!(build_jobs() >= 1);

        if let Some(v) = restore {
            std::env::set_var("TSI_JOBS", v);
        }
    }

    #[test]
    fn the_default_prefix_include_is_demoted_only_on_macos() {
        let flags = default_cppflags(Path::new("/p/include"));
        if cfg!(target_os = "macos") {
            assert_eq!(flags, "-idirafter /p/include");
        } else {
            assert_eq!(flags, "-I/p/include");
        }
    }

    #[test]
    fn a_package_cppflags_replaces_the_default_verbatim() {
        let json = r#"{
            "name": "p",
            "version": "1",
            "source": { "type": "tarball", "url": "https://example.com/x.tar.gz" },
            "build_system": "make",
            "env": { "CPPFLAGS": "-I$TSI_INSTALL_DIR/include" }
        }"#;
        let pkg = crate::core::package::parse_package_file(json)
            .unwrap()
            .remove(0);
        let env = build_env_with_package(Path::new("/p"), &pkg, false);

        // Later entries win when applied to a Command, so the package's value is
        // the effective one -- and it must reach the compiler as written. If it
        // were rewritten to -idirafter, the package could not opt out of the
        // demotion at all: -idirafter beats -I for the same directory in either
        // order.
        let effective = env
            .iter()
            .rfind(|(k, _)| k == "CPPFLAGS")
            .map(|(_, v)| v.clone())
            .unwrap();
        let view = view::dir(Path::new("/p"), "p", "1");
        assert_eq!(effective, format!("-I{}/include", view.display()));
        assert!(!effective.contains("-idirafter"), "{effective}");
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tsi-bs-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn pkg_with_build_system(system: &str) -> Package {
        let json = format!(
            r#"{{
                "name": "p",
                "version": "1",
                "source": {{ "type": "tarball", "url": "https://example.com/x.tar.gz" }},
                "build_system": "{}"
            }}"#,
            system
        );
        crate::core::package::parse_package_file(&json)
            .unwrap()
            .remove(0)
    }

    #[test]
    fn a_present_build_system_passes() {
        for (system, marker) in [
            ("cmake", "CMakeLists.txt"),
            ("meson", "meson.build"),
            ("autotools", "configure"),
            ("make", "Makefile"),
        ] {
            let dir = tmpdir(system);
            std::fs::write(dir.join(marker), "").unwrap();
            check_build_system_present(&pkg_with_build_system(system), &dir)
                .unwrap_or_else(|e| panic!("{system}: {e}"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_missing_build_system_is_reported_with_the_one_actually_shipped() {
        // mongodb's real shape: declared cmake, ships only SConstruct.
        let dir = tmpdir("scons");
        std::fs::write(dir.join("SConstruct"), "").unwrap();

        let err = check_build_system_present(&pkg_with_build_system("cmake"), &dir)
            .unwrap_err()
            .to_string();
        assert!(err.contains("CMakeLists.txt"), "{err}");
        assert!(err.contains("SConstruct"), "{err}");
        assert!(err.contains("SCons"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bare_source_tree_still_says_what_was_expected() {
        let dir = tmpdir("bare");
        let err = check_build_system_present(&pkg_with_build_system("meson"), &dir)
            .unwrap_err()
            .to_string();
        assert!(err.contains("meson.build"), "{err}");
        // Nothing to suggest, so no misleading "does contain" clause.
        assert!(!err.contains("does contain"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_builds_are_not_second_guessed() {
        let dir = tmpdir("custom");
        check_build_system_present(&pkg_with_build_system("custom"), &dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn any_make_variant_filename_counts() {
        for name in ["Makefile", "makefile", "GNUmakefile"] {
            let dir = tmpdir(&format!("mk-{name}"));
            std::fs::write(dir.join(name), "").unwrap();
            check_build_system_present(&pkg_with_build_system("make"), &dir).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    use crate::core::package::parse_package_file;

    fn pkg_with_make_args(args: &str) -> Package {
        let json = format!(
            r#"{{
                "name": "p",
                "version": "1",
                "source": {{ "type": "tarball", "url": "https://example.com/x.tar.gz" }},
                "build_system": "make",
                "make_args": {}
            }}"#,
            args
        );
        parse_package_file(&json).unwrap().remove(0)
    }

    #[test]
    fn make_args_expand_install_dir_before_make_sees_them() {
        let pkg = pkg_with_make_args(r#"["prefix=$TSI_INSTALL_DIR", "lib=lib"]"#);
        let args = make_args_with_prefix(&pkg, "/opt/tsi/install/libcap-2.70");
        assert_eq!(
            args,
            vec![
                "prefix=/opt/tsi/install/libcap-2.70",
                "lib=lib",
                "PREFIX=/opt/tsi/install/libcap-2.70",
            ]
        );
        // Nothing may reach make still holding the literal variable: make would
        // eat `$T` and leave "SI_INSTALL_DIR".
        assert!(!args.iter().any(|a| a.contains("$TSI_INSTALL_DIR")));
    }

    #[test]
    fn make_args_always_get_tsi_prefix_appended() {
        let args = make_args_with_prefix(&pkg_with_make_args("[]"), "/p");
        assert_eq!(args, vec!["PREFIX=/p"]);
    }

    #[test]
    fn meson_compiles_with_the_requested_number_of_jobs() {
        // harfbuzz was killed for lack of memory although TSI_JOBS was set.
        let args = meson_compile_args(Path::new("/b"), 3);
        assert_eq!(args, ["compile", "-C", "/b", "--jobs", "3"]);
    }

    #[test]
    fn meson_installs_into_a_single_lib_dir() {
        // Without --libdir, meson follows the host convention; on Debian and
        // Ubuntu that is lib/<triple>, where nothing TSI sets up ever looks.
        let args = meson_setup_args(Path::new("/b"), Path::new("/s"), "/p");
        let i = args
            .iter()
            .position(|a| a == "--libdir")
            .expect("no --libdir");
        assert_eq!(args[i + 1], "lib");
        assert_eq!(args[0], "setup");
    }

    #[test]
    fn autotools_make_args_reach_make_and_name_the_view() {
        // They were dropped on the floor: an autotools package could declare
        // make_args and nothing passed them to make. readline is the case that
        // needs them, and the path it needs is the view, where its
        // dependencies were linked -- not its own still-empty install dir.
        let pkg = pkg_with_make_args(r#"["SHLIB_LIBS=-L$TSI_INSTALL_DIR/lib -ltinfow"]"#);
        assert_eq!(
            autotools_make_args(&pkg, "/shared"),
            vec!["SHLIB_LIBS=-L/shared/lib -ltinfow"]
        );

        // No PREFIX= is appended here, unlike the make build system: configure
        // was already told where to install.
        assert!(autotools_make_args(&pkg_with_make_args("[]"), "/shared").is_empty());
    }

    #[test]
    fn cmake_flags_follow_the_packages_own_cppflags() {
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        let mut env = vec![pair("CPPFLAGS", "-I/p/include"), pair("CPPFLAGS", "")];
        mirror_cppflags(&mut env);
        assert!(!env.iter().any(|(k, _)| k == "CXXFLAGS"));

        env.push(pair("CPPFLAGS", "-DOWN"));
        mirror_cppflags(&mut env);
        assert!(env.contains(&pair("CXXFLAGS", "-DOWN")));
    }

    #[test]
    fn the_shared_prefix_in_the_users_path_does_not_reach_a_build() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = temp.path();
        std::fs::create_dir_all(prefix.join("install/bin")).unwrap();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        let mine = prefix.join("bin");
        let entries = [prefix.join("install/bin"), mine.clone()];
        let path = std::env::join_paths(entries).unwrap();
        assert_eq!(
            without_shared(path.to_str().unwrap(), prefix),
            mine.to_str().unwrap()
        );
    }
}
