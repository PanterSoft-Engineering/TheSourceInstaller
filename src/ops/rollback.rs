use crate::core::database::{Database, PreviousVersion};
use crate::ops::{link, view};
use anyhow::{bail, Context, Result};
use std::path::Path;

/// Switches `name` back to its kept previous version. The current version stays on
/// disk (unlinked) and becomes the new previous, so a second rollback undoes the first.
/// Returns (from_version, to_version).
pub fn rollback_package(name: &str, prefix: &Path, db: &mut Database) -> Result<(String, String)> {
    let pkg = match db.get(name) {
        Some(p) => p.clone(),
        None => bail!("{} is not installed", name),
    };
    let prev = match &pkg.previous {
        Some(p) => p.clone(),
        None => bail!("{} has no previous version to roll back to", name),
    };
    let prev_path = Path::new(&prev.install_path);
    if !prev_path.is_dir() {
        bail!(
            "Previous version {} of {} is missing from disk ({})",
            prev.version,
            name,
            prev_path.display()
        );
    }

    let main_install = prefix.join("install");
    crate::ops::uninstall::remove_symlinks_to_package(Path::new(&pkg.install_path), &main_install)?;
    link::create_symlinks(prev_path, &main_install).context("Link previous version")?;

    let deps = prev.dependencies.as_ref().unwrap_or(&pkg.dependencies);
    db.add(name, &prev.version, prev_path, deps)?;
    db.set_build_id(name, prev.build_id.clone())?;
    // Before the views: if those fail, the version switched away from stays known.
    db.set_previous(
        name,
        Some(PreviousVersion {
            version: pkg.version.clone(),
            install_path: pkg.install_path.clone(),
            build_id: pkg.build_id.clone(),
            dependencies: Some(pkg.dependencies.clone()),
        }),
    )?;
    view::refresh(prefix, name, db)?;
    Ok((pkg.version, prev.version))
}

/// Called after an upgrade installed and recorded the new version: unlinks the replaced
/// version but keeps its files as the one previous version, and deletes the older
/// previous version it displaces.
pub fn keep_old_install(
    name: &str,
    old: PreviousVersion,
    prefix: &Path,
    db: &mut Database,
) -> Result<()> {
    let Some(pkg) = db.get(name) else {
        return Ok(());
    };
    let current = pkg.install_path.clone();
    if let Some(oldest) = pkg.previous.clone() {
        if oldest.install_path != current && oldest.install_path != old.install_path {
            crate::ops::uninstall::remove_old_install(Path::new(&oldest.install_path), prefix)?;
        }
    }
    if old.install_path == current {
        // Same directory reused (reinstall of the same version): nothing to keep.
        return db.set_previous(name, None);
    }
    crate::ops::uninstall::remove_symlinks_to_package(
        Path::new(&old.install_path),
        &prefix.join("install"),
    )?;
    db.set_previous(name, Some(old))
}
