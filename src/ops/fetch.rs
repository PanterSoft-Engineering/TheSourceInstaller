use crate::core::package::Package;
use anyhow::{Context, Result};
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::time::Duration;

/// Fetches package sources (archive, git, or local) into dest_dir and returns the source tree path.
pub fn fetch(pkg: &Package, dest_dir: &Path, force: bool) -> Result<std::path::PathBuf> {
    let source_dir = dest_dir.join(format!("{}-{}", pkg.name, pkg.version));
    if source_dir.exists() && !force {
        return Ok(source_dir);
    }

    match pkg.source.source_type.as_str() {
        "tarball" | "zip" => fetch_archive(pkg, dest_dir, force),
        "git" => fetch_git(pkg, dest_dir, force),
        "local" => fetch_local(pkg, dest_dir),
        _ => Err(anyhow::anyhow!(
            "Unknown source type: {}",
            pkg.source.source_type
        )),
    }
}

/// Filename to cache a package's archive under, inside the shared sources dir.
///
/// Keyed on the package, not on the URL's basename. GitHub tag archives are all
/// called `v1.1.0.tar.gz`, so a basename-keyed cache hands the second package
/// with that tag the *first* package's source tree and builds it silently --
/// brotli 1.1.0's tree was compiled as capnproto 1.1.0 this way.
fn cached_archive_name(name: &str, version: &str, url: &str) -> String {
    let basename = url.rsplit('/').next().unwrap_or("");
    // Keep the extension: extract_archive dispatches on it (with a magic-byte
    // fallback), and a human looking in sources/ should still recognise the file.
    let ext = [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tar.Z"]
        .into_iter()
        .find(|e| {
            basename
                .to_ascii_lowercase()
                .ends_with(&e.to_ascii_lowercase())
        })
        .map(str::to_string)
        .or_else(|| {
            basename
                .rsplit_once('.')
                .filter(|(stem, e)| !stem.is_empty() && !e.is_empty() && e.len() <= 5)
                .map(|(_, e)| format!(".{}", e))
        })
        // Never empty: the extracted tree is `sources/<name>-<version>`, so an
        // extensionless archive name would collide with the directory itself.
        .unwrap_or_else(|| ".archive".to_string());
    format!("{}-{}{}", name, version, ext)
}

/// Removes the kept archive of `pkg`, so that the next fetch downloads it.
pub fn discard_archive(pkg: &Package, sources: &Path) -> Result<()> {
    let Some(url) = &pkg.source.url else {
        return Ok(());
    };
    let archive = sources.join(cached_archive_name(&pkg.name, &pkg.version, url));
    match std::fs::remove_file(&archive) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("Remove outdated {}", archive.display()))
        }
        _ => Ok(()),
    }
}

fn fetch_archive(pkg: &Package, dest_dir: &Path, force: bool) -> Result<std::path::PathBuf> {
    let url = pkg
        .source
        .url
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Missing URL for tarball source"))?;

    std::fs::create_dir_all(dest_dir).context("Failed to create dest dir")?;

    let archive_path = dest_dir.join(cached_archive_name(&pkg.name, &pkg.version, url));

    let urls = candidate_urls(url, &pkg.source.mirrors);

    // An archive kept from an earlier run is checked too: a truncated or corrupt one
    // must not reach the extraction.
    let expected = pkg.source.sha256.as_deref();
    if force || !archive_path.exists() || check_sha256(&archive_path, expected).is_err() {
        download_from_any(&urls, &archive_path, expected)?;
    }

    let target_dir = dest_dir.join(format!("{}-{}", pkg.name, pkg.version));
    if target_dir.exists() {
        std::fs::remove_dir_all(&target_dir).context("Failed to remove existing source dir")?;
    }

    // Unpack into a dedicated scratch dir. Extracting into `dest_dir` would list *all* sibling
    // source trees when counting entries, and the multi-entry branch would incorrectly move
    // unrelated packages into this package's target directory.
    let scratch = dest_dir.join(format!(".unpack-{}-{}", pkg.name, pkg.version));
    if scratch.exists() {
        std::fs::remove_dir_all(&scratch).context("Remove stale unpack scratch dir")?;
    }
    std::fs::create_dir_all(&scratch).context("Create unpack scratch dir")?;
    extract_archive(&archive_path, &scratch)?;

    let entries: Vec<_> = std::fs::read_dir(&scratch)?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_str().is_some_and(|n| !n.starts_with('.')))
        .collect();

    if entries.len() == 1 {
        let single = entries[0].path();
        if single.is_dir() {
            std::fs::rename(&single, &target_dir).context("Rename extracted dir")?;
        } else {
            std::fs::create_dir_all(&target_dir)?;
            std::fs::rename(&single, target_dir.join(entries[0].file_name()))
                .context("Move extracted file into source dir")?;
        }
    } else if entries.is_empty() {
        anyhow::bail!(
            "Archive contained no files after extract: {}",
            archive_path.display()
        );
    } else {
        std::fs::create_dir_all(&target_dir)?;
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                let dest = target_dir.join(e.file_name());
                std::fs::rename(&p, &dest).context("Move extracted dir")?;
            } else {
                std::fs::rename(&p, target_dir.join(e.file_name()))
                    .context("Move extracted file")?;
            }
        }
    }

    let _ = std::fs::remove_dir_all(&scratch);

    Ok(target_dir)
}

/// Sent with every download. ureq's default ("ureq/<version>") is refused by some
/// source hosts' bot filters -- freedesktop.org answered it with HTTP 418 while
/// serving the same tarball to a client that said who it was.
fn user_agent() -> String {
    format!(
        "tsi/{} (+{})",
        env!("CARGO_PKG_VERSION"),
        crate::repos::TSI_REPO
    )
}

/// How long a download may deliver no data before the attempt is abandoned. Not a
/// limit on the whole download: large sources on slow links take far longer.
const STALL_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });

/// Downloads to `<dest>.part` and renames onto `dest` only once the body was read
/// completely, so a file at `dest` is always a complete download.
pub fn download_file(url: &str, dest: &Path) -> Result<()> {
    let mut part_name = dest.as_os_str().to_owned();
    part_name.push(".part");
    let part = std::path::PathBuf::from(part_name);
    // A leftover from an interrupted run must not survive into this attempt.
    let _ = std::fs::remove_file(&part);
    let result = download_to(url, &part).and_then(|()| {
        std::fs::rename(&part, dest).context("Failed to move finished download into place")
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

fn download_to(url: &str, dest: &Path) -> Result<()> {
    let agent = ureq::AgentBuilder::new()
        .user_agent(&user_agent())
        .timeout_read(STALL_TIMEOUT)
        .build();
    let response = agent.get(url).call().map_err(|e| {
        let permanent = matches!(&e, ureq::Error::Status(code, _) if !retryable_status(*code));
        let err = anyhow::anyhow!("Download failed: {}", e);
        if permanent {
            err.context(PermanentDownloadError)
        } else {
            err
        }
    })?;

    let len = response
        .header("Content-Length")
        .and_then(|h| h.parse::<u64>().ok())
        .unwrap_or(0);

    let mut reader = response.into_reader();
    let mut file = File::create(dest).context("Failed to create file")?;
    let mut buf = [0u8; 8192];
    let mut downloaded: u64 = 0;

    loop {
        let n = reader.read(&mut buf).context("Read error")?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).context("Write error")?;
        downloaded += n as u64;
        if len > 0 && downloaded % (1024 * 1024) < 8192 {
            log::debug!("Downloaded {} / {} bytes", downloaded, len);
        }
    }
    if len > 0 && downloaded != len {
        anyhow::bail!("Download truncated: got {} of {} bytes", downloaded, len);
    }
    Ok(())
}

/// Marks a download failure that retrying cannot fix: the server answered, and
/// the answer was "no" (404, 403, 410, ...).
#[derive(Debug)]
struct PermanentDownloadError;

impl std::fmt::Display for PermanentDownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server refused the request; retrying will not help")
    }
}

/// Whether an HTTP status may succeed on a later attempt: server errors, and
/// the two client errors that mean "not now" rather than "no".
fn retryable_status(code: u16) -> bool {
    !(400..500).contains(&code) || code == 408 || code == 429
}

/// Seconds to wait after failed attempt `attempt` (0-based).
///
/// Long enough to ride out a resolver outage, not just a dropped packet. CI's
/// Intel macOS runners lose DNS for minutes at a time; with 1 s and 2 s between
/// three attempts, one such outage failed bison, npth and pango in a single
/// validation run while their hosts were fine.
fn retry_delay_secs(attempt: u32) -> u64 {
    const DELAYS: [u64; 4] = [2, 8, 30, 60];
    DELAYS[(attempt as usize).min(DELAYS.len() - 1)]
}

/// How many times to try a download: `TSI_FETCH_ATTEMPTS` when it is a positive
/// number, 5 otherwise.
fn fetch_attempts() -> u32 {
    std::env::var("TSI_FETCH_ATTEMPTS")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(5)
}

/// The primary URL followed by its mirrors, without repeats.
fn candidate_urls<'a>(url: &'a str, mirrors: &'a [String]) -> Vec<&'a str> {
    let mut urls = vec![url];
    for m in mirrors {
        if !urls.contains(&m.as_str()) {
            urls.push(m);
        }
    }
    urls
}

/// Download from the first URL that works. With more than one candidate each
/// gets at most two attempts, so a dead host costs seconds, not minutes; a
/// refusal (404, 403) moves on to the next host too, since a mirror may lack
/// the file. The error names every host tried.
fn download_from_any(urls: &[&str], dest: &Path, sha256: Option<&str>) -> Result<()> {
    if let [only] = urls {
        download_file_with_retry(only, dest)?;
        return check_sha256(dest, sha256).or_else(|e| {
            log::warn!("{e:#}. Downloading it once more.");
            download_file_with_retry(only, dest)?;
            check_sha256(dest, sha256)
        });
    }
    let mut failures = Vec::new();
    for url in urls {
        // A host that answers with the wrong file is as useless as one that does not answer.
        let fetched = download_attempts(url, dest, fetch_attempts().min(2))
            .and_then(|()| check_sha256(dest, sha256));
        match fetched {
            Ok(()) => return Ok(()),
            Err(e) => {
                log::warn!("Download from {} failed: {}. Trying the next host.", url, e);
                failures.push(format!("{}: {}", url, e));
            }
        }
    }
    anyhow::bail!(
        "Download failed from every host:\n  {}",
        failures.join("\n  ")
    )
}

/// Removes `archive` and fails if it does not have the checksum of the definition.
fn check_sha256(archive: &Path, expected: Option<&str>) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let actual =
        crate::util::sha256::sha256_file(archive).context("Computing SHA-256 of archive")?;
    if actual != expected.to_lowercase() {
        let _ = std::fs::remove_file(archive);
        anyhow::bail!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            archive.display(),
            expected,
            actual
        );
    }
    log::debug!("SHA-256 verified for {}", archive.display());
    Ok(())
}

/// Download `url` to `dest`, retrying transient failures with backoff
/// (see `retry_delay_secs`). A refusal from the server fails at once.
fn download_file_with_retry(url: &str, dest: &Path) -> Result<()> {
    download_attempts(url, dest, fetch_attempts())
}

fn download_attempts(url: &str, dest: &Path, max_attempts: u32) -> Result<()> {
    for attempt in 0..max_attempts {
        match download_file(url, dest) {
            Ok(()) => return Ok(()),
            Err(e) if e.downcast_ref::<PermanentDownloadError>().is_some() => return Err(e),
            Err(e) if attempt + 1 < max_attempts => {
                let wait = retry_delay_secs(attempt);
                log::warn!(
                    "Download attempt {} of {} failed: {}. Retrying in {}s…",
                    attempt + 1,
                    max_attempts,
                    e,
                    wait
                );
                std::thread::sleep(std::time::Duration::from_secs(wait));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn detect_archive_format_from_magic(archive: &Path) -> Option<&'static str> {
    let mut f = File::open(archive).ok()?;
    let mut buf = [0u8; 6];
    // A single `read` may return a short count even on a local file; fill the whole
    // buffer so the longest signature (xz, 6 bytes) can always be compared.
    let n = read_up_to(&mut f, &mut buf)?;
    let head = &buf[..n];
    let starts_with = |sig: &[u8]| head.starts_with(sig);

    if starts_with(&[0x1f, 0x8b]) {
        return Some("gz");
    }
    // xz: FD '7' 'z' 'X' 'Z' 00
    if starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        return Some("xz");
    }
    if starts_with(b"BZh") {
        return Some("bz2");
    }
    if starts_with(&[0x50, 0x4b, 0x03]) || starts_with(&[0x50, 0x4b, 0x05]) {
        return Some("zip");
    }
    None
}

/// Reads until `buf` is full or EOF, returning the number of bytes read.
fn read_up_to(f: &mut File, buf: &mut [u8]) -> Option<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match std::io::Read::read(f, &mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    Some(filled)
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    let ext = archive.extension().and_then(|e| e.to_str()).unwrap_or("");
    let path_str = archive.to_string_lossy();

    if path_str.ends_with(".zip") {
        extract_zip(archive, dest)?;
    } else if path_str.ends_with(".tar.gz") || path_str.ends_with(".tgz") || ext == "gz" {
        extract_tar_gz(archive, dest)?;
    } else if path_str.ends_with(".tar.xz") || path_str.ends_with(".txz") || ext == "xz" {
        extract_tar_xz(archive, dest)?;
    } else if path_str.ends_with(".tar.bz2") || path_str.ends_with(".tbz2") {
        extract_tar_bz2(archive, dest)?;
    } else if path_str.ends_with(".tar") {
        extract_tar(archive, dest)?;
    } else {
        let detected = detect_archive_format_from_magic(archive);
        match detected {
            Some("gz") => extract_tar_gz(archive, dest)?,
            Some("xz") => extract_tar_xz(archive, dest)?,
            Some("bz2") => extract_tar_bz2(archive, dest)?,
            Some("zip") => extract_zip(archive, dest)?,
            Some(_) => return Err(anyhow::anyhow!("Unsupported archive format: {}", path_str)),
            None => return Err(anyhow::anyhow!("Unsupported archive format: {}", path_str)),
        }
    }
    Ok(())
}

fn extract_tar_with<R: Read>(reader: R, dest: &Path) -> Result<()> {
    let mut tar = tar::Archive::new(reader);
    tar.unpack(dest).context("Extract tar")?;
    Ok(())
}

fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive).context("Open archive")?;
    let dec = flate2::read::GzDecoder::new(BufReader::new(file));
    extract_tar_with(dec, dest)
}

fn extract_tar_xz(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive).context("Open archive")?;
    let dec = xz2::read::XzDecoder::new(BufReader::new(file));
    extract_tar_with(dec, dest)
}

fn extract_tar_bz2(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive).context("Open archive")?;
    let dec = bzip2::read::BzDecoder::new(BufReader::new(file));
    extract_tar_with(dec, dest)
}

fn extract_tar(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive).context("Open archive")?;
    extract_tar_with(BufReader::new(file), dest)
}

fn extract_zip(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive).context("Open archive")?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).context("Open zip")?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).context("Zip entry")?;
        let name = entry.name().context("Zip entry name")?.into_owned();
        if name.contains("..") {
            continue;
        }
        let out_path = dest.join(&name);
        if !out_path.starts_with(dest) {
            continue;
        }
        if name.ends_with('/') {
            std::fs::create_dir_all(&out_path).context("Create dir")?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent).context("Create parent")?;
            }
            let mut out = File::create(&out_path).context("Create file")?;
            std::io::copy(&mut entry, &mut out).context("Extract file")?;
        }
    }
    Ok(())
}

fn fetch_git(pkg: &Package, dest_dir: &Path, force: bool) -> Result<std::path::PathBuf> {
    let url = pkg
        .source
        .url
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Missing URL for git source"))?;

    let clone_dir = dest_dir.join(format!("{}-{}", pkg.name, pkg.version));
    if clone_dir.exists() {
        if force {
            std::fs::remove_dir_all(&clone_dir).context("Remove existing")?;
        } else {
            // Cache hit: still make sure submodules are synced, since packages fetched by an
            // older tsi version (or cloned before this check existed) may not have them.
            // This is a no-op if submodules are already initialized.
            update_submodules(&clone_dir)?;
            return Ok(clone_dir);
        }
    }

    // Build in a temporary sibling and rename when every step succeeded, so `clone_dir`
    // (what the cache-hit branch accepts) only ever holds a finished clone.
    let tmp_dir = dest_dir.join(format!(".clone-{}-{}", pkg.name, pkg.version));
    if tmp_dir.exists() {
        std::fs::remove_dir_all(&tmp_dir).context("Remove stale clone scratch dir")?;
    }
    if let Err(e) = clone_into(pkg, url, &tmp_dir) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }
    std::fs::rename(&tmp_dir, &clone_dir).context("Move finished clone into place")?;

    Ok(clone_dir)
}

/// `git` for a command that talks to a server: over HTTP(S) it aborts once the
/// transfer stays under 1 byte/s for `STALL_TIMEOUT`, where git would otherwise
/// wait forever. Values the user already set win.
pub(crate) fn network_git() -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    for (key, value) in [
        ("GIT_HTTP_LOW_SPEED_LIMIT", 1),
        ("GIT_HTTP_LOW_SPEED_TIME", STALL_TIMEOUT.as_secs()),
    ] {
        if std::env::var_os(key).is_none() {
            cmd.env(key, value.to_string());
        }
    }
    cmd
}

fn update_submodules(dir: &Path) -> Result<()> {
    let status = network_git()
        .args(["submodule", "update", "--init", "--recursive"])
        .current_dir(dir)
        .status()
        .context("git submodule update")?;
    if !status.success() {
        return Err(anyhow::anyhow!("git submodule update failed"));
    }
    Ok(())
}

fn clone_into(pkg: &Package, url: &str, clone_dir: &Path) -> Result<()> {
    let mut cmd = network_git();
    cmd.arg("clone");
    // Use a shallow clone when no specific commit is pinned — safe for branch/tag fetches
    // and significantly faster for large repositories.
    if pkg.source.commit.is_none() {
        cmd.args(["--depth", "1"]);
    }
    if let Some(ref branch) = pkg.source.branch {
        cmd.args(["--branch", branch]);
    } else if let Some(ref tag) = pkg.source.tag {
        cmd.args(["--branch", tag]);
    }
    cmd.arg(url).arg(clone_dir);

    let status = cmd.status().context("Failed to run git clone")?;
    if !status.success() {
        return Err(anyhow::anyhow!("git clone failed"));
    }

    if let Some(ref commit) = pkg.source.commit {
        let status = std::process::Command::new("git")
            .args(["checkout", commit])
            .current_dir(clone_dir)
            .status()
            .context("git checkout")?;
        if !status.success() {
            return Err(anyhow::anyhow!("git checkout failed"));
        }
    }

    // GitHub (and similar) archive tarballs omit submodules; clone-based packages often need them.
    update_submodules(clone_dir)
}

fn fetch_local(pkg: &Package, dest_dir: &Path) -> Result<std::path::PathBuf> {
    let path = pkg
        .source
        .path
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Missing path for local source"))?;

    let src = Path::new(path);
    if !src.exists() {
        return Err(anyhow::anyhow!("Local path does not exist: {}", path));
    }

    let dest = dest_dir.join(format!("{}-{}", pkg.name, pkg.version));
    if dest.exists() {
        std::fs::remove_dir_all(&dest).context("Remove existing")?;
    }
    copy_dir_all(src, &dest)?;
    Ok(dest)
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        // `file_type()` doesn't follow symlinks; a symlink-to-directory needs `metadata()`
        // (which does follow them) to be recognized and recursed into instead of being
        // passed to `fs::copy`, which only supports regular files.
        if ty.is_dir() || (ty.is_symlink() && entry.path().is_dir()) {
            copy_dir_all(&entry.path(), &dst_path)?;
        } else {
            std::fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::cached_archive_name;

    #[test]
    fn same_tag_filename_from_two_projects_does_not_share_a_cache_entry() {
        let brotli = cached_archive_name(
            "brotli",
            "1.1.0",
            "https://github.com/google/brotli/archive/refs/tags/v1.1.0.tar.gz",
        );
        let capnproto = cached_archive_name(
            "capnproto",
            "1.1.0",
            "https://github.com/capnproto/capnproto/archive/refs/tags/v1.1.0.tar.gz",
        );
        assert_eq!(brotli, "brotli-1.1.0.tar.gz");
        assert_eq!(capnproto, "capnproto-1.1.0.tar.gz");
        assert_ne!(brotli, capnproto);
    }

    #[test]
    fn archive_extension_survives_renaming() {
        for (url, want) in [
            ("https://example.com/p-1.tar.gz", "p-1.tar.gz"),
            ("https://example.com/p-1.tar.xz", "p-1.tar.xz"),
            ("https://example.com/p-1.tar.bz2", "p-1.tar.bz2"),
            ("https://example.com/p-1.tgz", "p-1.tgz"),
            ("https://example.com/p-1.zip", "p-1.zip"),
            // No usable extension: must still not collide with the extracted
            // tree, which is `sources/p-1`.
            ("https://example.com/download", "p-1.archive"),
            ("https://example.com/", "p-1.archive"),
        ] {
            assert_eq!(cached_archive_name("p", "1", url), want, "url: {}", url);
        }
    }

    use super::*;

    /// Builds a `.tar` of `files` and wraps it with `compress`.
    fn make_tar(files: &[(&str, &[u8])], compress: impl Fn(Vec<u8>) -> Vec<u8>) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, body) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *body).unwrap();
        }
        compress(builder.into_inner().unwrap())
    }

    fn gzip(data: Vec<u8>) -> Vec<u8> {
        use std::io::Write;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&data).unwrap();
        enc.finish().unwrap()
    }

    fn xz(data: Vec<u8>) -> Vec<u8> {
        use std::io::Write;
        let mut enc = xz2::write::XzEncoder::new(Vec::new(), 1);
        enc.write_all(&data).unwrap();
        enc.finish().unwrap()
    }

    fn bzip2(data: Vec<u8>) -> Vec<u8> {
        use std::io::Write;
        let mut enc = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        enc.write_all(&data).unwrap();
        enc.finish().unwrap()
    }

    fn write_temp(name: &str, bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    #[test]
    fn extracts_every_supported_compression() {
        for (name, bytes) in [
            ("src.tar.gz", make_tar(&[("a.txt", b"hi")], gzip)),
            ("src.tgz", make_tar(&[("a.txt", b"hi")], gzip)),
            ("src.tar.xz", make_tar(&[("a.txt", b"hi")], xz)),
            ("src.tar.bz2", make_tar(&[("a.txt", b"hi")], bzip2)),
            ("src.tar", make_tar(&[("a.txt", b"hi")], |d| d)),
        ] {
            let (dir, archive) = write_temp(name, &bytes);
            let dest = dir.path().join("out");
            std::fs::create_dir_all(&dest).unwrap();
            extract_archive(&archive, &dest).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(
                std::fs::read_to_string(dest.join("a.txt")).unwrap(),
                "hi",
                "{name}"
            );
        }
    }

    #[test]
    fn falls_back_to_magic_bytes_for_a_misnamed_archive() {
        // Servers hand out extensionless or wrongly-named downloads; the content decides.
        for (name, bytes) in [
            ("download", make_tar(&[("a.txt", b"hi")], gzip)),
            ("download.bin", make_tar(&[("a.txt", b"hi")], xz)),
            // No '?' here: Windows refuses to create such a file, and the cache
            // names downloads <pkg>-<version>.<ext>, so it never sees one.
            ("release.raw", make_tar(&[("a.txt", b"hi")], bzip2)),
        ] {
            let (dir, archive) = write_temp(name, &bytes);
            let dest = dir.path().join("out");
            std::fs::create_dir_all(&dest).unwrap();
            extract_archive(&archive, &dest).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(dest.join("a.txt").is_file(), "{name}");
        }
    }

    #[test]
    fn unrecognizable_content_is_an_error_not_a_silent_success() {
        let (dir, archive) = write_temp("mystery.bin", b"not an archive at all");
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let err = extract_archive(&archive, &dest).unwrap_err();
        assert!(
            err.to_string().contains("Unsupported archive format"),
            "got: {err}"
        );
    }

    // Tar traversal is tar-rs's guarantee (it rejects `..` on both read and write, so
    // such an archive can't even be built here). The zip loop below is our own code.
    #[test]
    fn zip_entries_cannot_escape_the_destination() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            use std::io::Write;
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = Default::default();
            zip.start_file("../escaped.txt", opts).unwrap();
            zip.write_all(b"pwned").unwrap();
            zip.start_file("safe.txt", opts).unwrap();
            zip.write_all(b"ok").unwrap();
            zip.finish().unwrap();
        }
        let (dir, archive) = write_temp("evil.zip", &buf.into_inner());
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();

        extract_archive(&archive, &dest).unwrap();
        assert!(
            !dir.path().join("escaped.txt").exists(),
            "zip escaped the destination directory"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("safe.txt")).unwrap(),
            "ok"
        );
    }

    #[test]
    fn nested_zip_paths_are_created() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            use std::io::Write;
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = Default::default();
            zip.start_file("pkg-1.0/src/main.c", opts).unwrap();
            zip.write_all(b"int main(){}").unwrap();
            zip.finish().unwrap();
        }
        let (dir, archive) = write_temp("pkg.zip", &buf.into_inner());
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();

        extract_archive(&archive, &dest).unwrap();
        assert!(dest.join("pkg-1.0/src/main.c").is_file());
    }

    #[test]
    fn magic_detection_recognizes_each_format() {
        for (bytes, expected) in [
            (make_tar(&[("a", b"x")], gzip), "gz"),
            (make_tar(&[("a", b"x")], xz), "xz"),
            (make_tar(&[("a", b"x")], bzip2), "bz2"),
        ] {
            let (_d, path) = write_temp("blob", &bytes);
            assert_eq!(detect_archive_format_from_magic(&path), Some(expected));
        }

        let (_d, path) = write_temp("blob", b"plain text file");
        assert_eq!(detect_archive_format_from_magic(&path), None);

        // Shorter than any magic signature: must not panic on the slice.
        let (_d, path) = write_temp("blob", b"\x1f");
        assert_eq!(detect_archive_format_from_magic(&path), None);
    }

    #[test]
    fn local_source_must_exist() {
        let pkg: crate::core::package::Package = {
            let json = r#"{"name":"p","version":"1.0",
                "source":{"type":"local","path":"/definitely/not/here"}}"#;
            crate::core::package::parse_package_file(json).unwrap()[0].clone()
        };
        let dir = tempfile::tempdir().unwrap();
        let err = fetch(&pkg, dir.path(), false).unwrap_err();
        assert!(err.to_string().contains("does not exist"), "got: {err}");
    }

    #[test]
    fn unknown_source_type_is_rejected() {
        let json = r#"{"name":"p","version":"1.0","source":{"type":"carrier-pigeon"}}"#;
        let pkg = crate::core::package::parse_package_file(json).unwrap()[0].clone();
        let dir = tempfile::tempdir().unwrap();
        let err = fetch(&pkg, dir.path(), false).unwrap_err();
        assert!(
            err.to_string().contains("Unknown source type"),
            "got: {err}"
        );
    }

    #[test]
    fn copy_dir_all_copies_nested_trees() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("a/b")).unwrap();
        std::fs::write(src.join("top.txt"), "top").unwrap();
        std::fs::write(src.join("a/b/deep.txt"), "deep").unwrap();

        let dst = dir.path().join("dst");
        copy_dir_all(&src, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("top.txt")).unwrap(), "top");
        assert_eq!(
            std::fs::read_to_string(dst.join("a/b/deep.txt")).unwrap(),
            "deep"
        );
    }

    #[test]
    fn truncated_download_leaves_nothing_at_the_final_path() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut s = stream.unwrap();
                let mut req = [0u8; 1024];
                let _ = std::io::Read::read(&mut s, &mut req);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort");
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("p-1.tar.gz");
        std::fs::write(dir.path().join("p-1.tar.gz.part"), "stale").unwrap();
        assert!(download_file(&format!("http://127.0.0.1:{port}/x"), &dest).is_err());
        assert!(!dest.exists());
        assert!(!dir.path().join("p-1.tar.gz.part").exists());
    }

    /// Serve `n` requests on a local port, each answered with `reply`.
    fn serve(reply: &'static [u8], n: usize) -> u16 {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(n) {
                let mut s = stream.unwrap();
                let mut req = [0u8; 1024];
                let _ = std::io::Read::read(&mut s, &mut req);
                let _ = s.write_all(reply);
            }
        });
        port
    }

    #[test]
    fn a_host_with_the_wrong_file_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.tar.gz");
        let address = |port| format!("http://127.0.0.1:{port}/a.tar.gz");
        let wrong = address(serve(
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\npage",
            5,
        ));
        let right = address(serve(
            b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\narchive",
            1,
        ));
        let sum = crate::util::sha256::sha256_hex(b"archive");
        download_from_any(&[&wrong, &right], &dest, Some(&sum)).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "archive");

        for urls in [&[wrong.as_str()][..], &[&wrong, &wrong]] {
            let err = download_from_any(urls, &dest, Some(&sum)).unwrap_err();
            assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");
            assert!(!dest.exists(), "the wrong file stays");
        }
    }

    #[test]
    fn download_falls_over_to_a_working_mirror() {
        let dead = serve(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n", 4);
        let good = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello", 1);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("p-1.tar.gz");
        let a = format!("http://127.0.0.1:{dead}/x");
        let b = format!("http://127.0.0.1:{good}/x");
        download_from_any(&[a.as_str(), b.as_str()], &dest, None).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
    }

    #[test]
    fn download_names_every_host_when_all_fail() {
        let one = serve(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n", 4);
        let two = serve(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n", 4);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("p-1.tar.gz");
        let a = format!("http://127.0.0.1:{one}/x");
        let b = format!("http://127.0.0.1:{two}/x");
        let err = download_from_any(&[a.as_str(), b.as_str()], &dest, None).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&a) && msg.contains(&b), "{msg}");
        assert!(!dest.exists());
    }

    #[test]
    fn candidate_urls_put_the_primary_first_and_drop_repeats() {
        let m = vec![
            "https://b/x".to_string(),
            "https://a/x".to_string(),
            "https://b/x".to_string(),
        ];
        assert_eq!(
            candidate_urls("https://a/x", &m),
            vec!["https://a/x", "https://b/x"]
        );
        assert_eq!(candidate_urls("https://a/x", &[]), vec!["https://a/x"]);
    }

    #[test]
    fn mirrors_are_read_from_the_definition() {
        let json = r#"{"name":"p","version":"1.0","source":{"type":"tarball",
            "url":"https://a/x.tar.gz","mirrors":["https://b/x.tar.gz"],"sha256":"00"}}"#;
        let pkg = crate::core::package::parse_package_file(json).unwrap()[0].clone();
        assert_eq!(pkg.source.mirrors, vec!["https://b/x.tar.gz"]);
    }

    #[test]
    fn stalled_download_gives_up() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = std::io::Read::read(&mut s, &mut req);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort");
            // Keep the connection open and silent until the client has given up.
            let _ = held.recv_timeout(std::time::Duration::from_secs(20));
        });
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("p-1.tar.gz");
        let start = std::time::Instant::now();
        assert!(download_file(&format!("http://127.0.0.1:{port}/x"), &dest).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
        assert!(!dest.exists());
        drop(release);
        server.join().unwrap();
    }

    #[test]
    fn server_that_never_answers_gives_up() {
        // Bound but never accepted: the connection opens, no response ever comes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("p-1.tar.gz");
        let start = std::time::Instant::now();
        assert!(download_file(&format!("http://127.0.0.1:{port}/x"), &dest).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
        assert!(!dest.exists());
    }

    #[test]
    fn stalled_download_is_retried_and_completes() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut open = Vec::new();
            for (attempt, stream) in listener.incoming().take(2).enumerate() {
                let mut s = stream.unwrap();
                let mut req = [0u8; 1024];
                let _ = std::io::Read::read(&mut s, &mut req);
                let body = if attempt == 0 { "he" } else { "hello" };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{body}");
                // Keep the stalled connection open instead of closing it.
                open.push(s);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("p-1.tar.gz");
        download_file_with_retry(&format!("http://127.0.0.1:{port}/x"), &dest).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "hello");
    }

    #[test]
    fn stalled_git_clone_gives_up() {
        // Bound but never accepted: the connection opens, no response ever comes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let json = format!(
            r#"{{"name":"p","version":"1.0","source":{{"type":"git","url":"http://127.0.0.1:{port}/r.git"}}}}"#
        );
        let pkg = crate::core::package::parse_package_file(&json).unwrap()[0].clone();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("sources");
        std::fs::create_dir_all(&dest).unwrap();
        let (done, result) = std::sync::mpsc::channel();
        let target = dest.clone();
        std::thread::spawn(move || done.send(fetch(&pkg, &target, false).is_err()));
        let failed = result.recv_timeout(std::time::Duration::from_secs(20));
        assert_eq!(failed, Ok(true), "clone did not give up");
        assert!(!dest.join("p-1.0").exists());
    }

    #[test]
    fn failed_git_checkout_leaves_no_clone_behind() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let git = |args: &[&str], cwd: &Path| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(cwd)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            assert!(ok, "git {args:?}");
        };
        std::fs::create_dir_all(&repo).unwrap();
        git(&["init", "-q"], &repo);
        std::fs::write(repo.join("f"), "x").unwrap();
        git(&["add", "f"], &repo);
        git(&["commit", "-q", "-m", "c"], &repo);

        let json = format!(
            r#"{{"name":"p","version":"1.0","source":{{"type":"git","url":{},"commit":"deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"}}}}"#,
            // JSON-quoted: a Windows path's backslashes are not valid JSON escapes.
            serde_json::to_string(&repo.display().to_string()).unwrap()
        );
        let pkg = crate::core::package::parse_package_file(&json).unwrap()[0].clone();
        let dest = dir.path().join("sources");
        assert!(fetch(&pkg, &dest, false).is_err());
        assert!(!dest.join("p-1.0").exists());
        assert!(!dest.join(".clone-p-1.0").exists());
    }

    #[test]
    fn downloads_identify_as_tsi() {
        let ua = user_agent();
        assert!(ua.starts_with("tsi/"), "{ua}");
        assert!(!ua.contains("ureq"), "{ua}");
    }

    #[test]
    fn only_refusals_are_permanent() {
        for code in [400, 401, 403, 404, 410] {
            assert!(!retryable_status(code), "{code}");
        }
        for code in [408, 429, 500, 502, 503, 504] {
            assert!(retryable_status(code), "{code}");
        }
    }

    #[test]
    fn retries_wait_long_enough_for_a_dns_outage() {
        let total: u64 = (0..4).map(retry_delay_secs).sum();
        assert!(total >= 90, "only {total}s of backoff");
        assert!(retry_delay_secs(0) < retry_delay_secs(3));
        assert_eq!(retry_delay_secs(50), retry_delay_secs(3));
    }

    #[test]
    fn permanent_marker_survives_as_context() {
        let e = anyhow::anyhow!("Download failed: 404").context(PermanentDownloadError);
        assert!(e.downcast_ref::<PermanentDownloadError>().is_some());
        assert!(format!("{e:#}").contains("404"));
    }
}
