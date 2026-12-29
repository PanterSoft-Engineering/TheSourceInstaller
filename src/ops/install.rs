use crate::core::database::Database;
use crate::core::package::Package;
use crate::ops::build;
use crate::ops::fetch;
use crate::ops::link;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

fn is_dir_empty(dir: &Path) -> Result<bool> {
    let mut entries =
        std::fs::read_dir(dir).with_context(|| format!("Read install dir {}", dir.display()))?;
    Ok(entries.next().is_none())
}

fn check_installed_something(pkg: &Package, install_dir: &Path) -> Result<()> {
    // A build that exits zero having installed nothing is not a success. It is
    // usually a package whose install step ignored the prefix it was given:
    // liburing ran `./configure` with no --prefix and then `make install
    // prefix=...`, which cannot retarget the paths configure had already baked
    // in, so the files landed in /usr and TSI reported OK over an empty tree.
    if is_dir_empty(install_dir)? {
        anyhow::bail!(
            "{} installed no files into {}. Its build succeeded, so the install step \
             most likely wrote somewhere else -- check that the package passes the \
             prefix to configure, not only to `make install`.",
            pkg.name,
            install_dir.display()
        );
    }
    Ok(())
}

/// Replaces whatever a failed build left in `install_dir` by the version set aside.
fn put_back(previous: &Path, install_dir: &Path) -> Result<()> {
    if install_dir.exists() {
        std::fs::remove_dir_all(install_dir).context("Remove the failed install")?;
    }
    std::fs::rename(previous, install_dir).context("Put the installed version back")
}

/// Where a forced rebuild keeps the working install in `install_dir` until it is done.
fn set_aside(install_dir: &Path) -> PathBuf {
    let name = install_dir.file_name().unwrap_or_default();
    install_dir.with_file_name(format!(".{}.previous", name.to_string_lossy()))
}

/// Puts back what a killed forced rebuild had set aside, for every installed package:
/// the next builds may use one of them without building it.
pub fn restore_interrupted(db: &Database) -> Result<()> {
    for p in db.list() {
        let install_dir = Path::new(&p.install_path);
        let previous = set_aside(install_dir);
        if previous.exists() {
            put_back(&previous, install_dir)
                .with_context(|| format!("Restore {}@{}", p.name, p.version))?;
        }
    }
    Ok(())
}

/// Fetches, builds, links, and records a package under prefix.
pub fn install_package(
    pkg: &Package,
    prefix: &Path,
    db: &mut Database,
    force: bool,
    isolated: bool,
    verbose: bool,
) -> Result<()> {
    // A metapackage has nothing of its own to fetch, build or link: recording it
    // (with its dependencies, which the resolver has already installed) is the
    // whole job. `autotools` previously had to name *some* source to satisfy the
    // schema and downloaded GNU hello on every install.
    if pkg.build_system == "meta" {
        let deps: Vec<String> = pkg
            .dependencies
            .iter()
            .chain(pkg.build_dependencies.iter())
            .cloned()
            .collect();
        let marker = prefix
            .join("install")
            .join(format!("{}-{}", pkg.name, pkg.version));
        std::fs::create_dir_all(&marker).context("Create metapackage record dir")?;
        db.add(&pkg.name, &pkg.version, &marker, &deps)?;
        return Ok(());
    }

    let sources_dir = prefix.join("sources");
    let build_dir = prefix
        .join("build")
        .join(format!("{}-{}", pkg.name, pkg.version));
    let install_dir = prefix
        .join("install")
        .join(format!("{}-{}", pkg.name, pkg.version));
    let main_install = prefix.join("install");

    std::fs::create_dir_all(&sources_dir).context("Create sources dir")?;

    let fetched_dir = fetch::fetch(pkg, &sources_dir, force)?;
    let source_dir = pkg
        .source_dir
        .as_deref()
        .map(|sub| fetched_dir.join(sub))
        .unwrap_or(fetched_dir);

    if !source_dir.is_dir() {
        anyhow::bail!(
            "source_dir {:?} does not exist or is not a directory (check package source_dir)",
            source_dir
        );
    }

    if force && build_dir.exists() {
        std::fs::remove_dir_all(&build_dir).context("Remove build dir for --force")?;
    }

    // Start from an empty install dir so leftovers of a failed run cannot pass
    // the "installed no files" check or mix into this install. A recorded,
    // working install of this same version is only wiped on --force, since
    // symlinks in the shared prefix point into it.
    let recorded = db.get(&pkg.name).is_some_and(|i| i.version == pkg.version);
    let previous = set_aside(&install_dir);
    if recorded && previous.exists() {
        // An earlier forced rebuild was killed halfway; what it left is not the working install.
        put_back(&previous, &install_dir)?;
    }
    if (force || !recorded) && install_dir.exists() {
        if recorded {
            // Kept until the new build is done: a failed rebuild must not cost the working one.
            std::fs::rename(&install_dir, &previous).context("Set the installed version aside")?;
        } else {
            std::fs::remove_dir_all(&install_dir).context("Clean stale install dir")?;
        }
    }

    let log_path = build::log_path(prefix, &pkg.name);
    build::begin_log(&log_path);
    let build_result = build::build(
        pkg,
        &source_dir,
        &build_dir,
        &install_dir,
        prefix,
        isolated,
        verbose,
    )
    .and_then(|()| check_installed_something(pkg, &install_dir));
    build::end_log(&log_path, build_result.as_ref().err());
    if previous.exists() {
        if build_result.is_err() {
            put_back(&previous, &install_dir)?;
        } else {
            // Renamed first: killed while deleting, half of it must not be put back.
            let replaced = previous.with_extension("replaced");
            if replaced.exists() {
                std::fs::remove_dir_all(&replaced).context("Remove an older replaced install")?;
            }
            std::fs::rename(&previous, &replaced).context("Retire the replaced install")?;
            std::fs::remove_dir_all(&replaced).context("Remove the replaced install")?;
        }
    }
    build_result?;

    link::create_symlinks(&install_dir, &main_install)?;

    let deps: Vec<String> = pkg
        .dependencies
        .iter()
        .chain(pkg.build_dependencies.iter())
        .cloned()
        .collect();
    db.add(&pkg.name, &pkg.version, &install_dir, &deps)?;

    Ok(())
}
