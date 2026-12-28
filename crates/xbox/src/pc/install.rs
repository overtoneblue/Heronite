use std::fs;
use std::os::fd::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{anyhow, ensure, Result};
use heronite_data::install_health::{is_path_storage_unavailable, MountCache, Mounts};
use heronite_data::models::LocalMetaFile;
use heronite_data::proc::{Cancel, Run};
use heronite_data::{install_size, json_store, sideload, xbox, DataPaths};
use heronite_i18n::tr;
use heronite_launch::net::SystemNet;
use heronite_launch::xbox::pc::{ensure, ensure_runtime, ferestre, root};
use heronite_platform::flatpak;
use serde_json::{json, Value};

use super::library::{game_key, installed, marker, pending, record, refresh, Record};
use super::{busy, checked, output, signed_in, SESSION};

fn product(paths: &DataPaths, app: &str) -> Result<String> {
    let metas: LocalMetaFile = json_store::read(&paths.local_meta())?;
    let id = metas.games.get(app).filter(|m| m.app_name == app).and_then(xbox::product_id);
    id.map(str::to_ascii_uppercase).ok_or_else(|| anyhow!(tr!("This game has no install action.")))
}

fn transfer(
    mut cmd: Command,
    cancel: &Cancel,
    error: &str,
    mut reservation: Option<(&Path, String)>,
    progress: &mut dyn FnMut(u64, u64, u64),
) -> Result<()> {
    ensure!(!cancel.is_requested(), "cancelled");
    cmd.env("XODUS_PROGRESS", "json").env("FERESTRE_GUI_CANCELLATION", "1");
    let mut failure = error;
    let mut on_line = |line: &str| {
        // Ferestre checks that a new destination is empty before it
        // announces it. Tag it now so even a killed launcher can resume.
        if let Some((path, announcement)) = &reservation {
            if (line == announcement || line.starts_with("FERESTRE_PROGRESS ")) && fs::File::create_new(path).is_ok() {
                reservation = None;
            }
        }
        if let Some(text) = line.strip_prefix("FERESTRE_PROGRESS ") {
            let Ok(doc) = serde_json::from_str::<Value>(text) else { return };
            if doc["schema"] == 1 {
                if let (Some(now), Some(total)) = (doc["completedBytes"].as_u64(), doc["totalBytes"].as_u64()) {
                    progress(now, total, doc["networkBytes"].as_u64().unwrap_or(0));
                }
            }
        } else if let Some(code) = line.strip_prefix("FERESTRE_TRANSFER_DIAGNOSTIC_V1 ") {
            failure = match code.split_whitespace().next() {
                Some("license") => tr!("Check that you own this game or have an active Game Pass subscription."),
                Some("authentication") => tr!("Sign in to Xbox in Stores and apps to play this game."),
                Some("disk-space") => tr!("Not enough disk space"),
                Some("metadata-invalid") => tr!("Could not verify the Xbox package. Try again later."),
                Some("metadata-network" | "transfer-connect" | "transfer-timeout" | "transfer-idle" | "transfer-eof") => {
                    tr!("Could not connect")
                }
                Some("transfer-integrity") => tr!("The downloaded file does not match its signature"),
                Some("installation-busy") => tr!("Another operation is running for this game"),
                _ => failure,
            };
        } else if line.trim_start().starts_with("not entitled to this content") {
            failure = tr!("Check that you own this game or have an active Game Pass subscription.");
        } else if line.contains("XODUS_REQUIRE_SIGNED_PACKAGE") || line.contains("xvd-key fetch") {
            failure = tr!("Could not verify the Xbox package. Try again later.");
        }
    };
    // A normal signal would leave the downloader in its separate process group.
    let result = Run::new()
        .cancel_by_eof()
        .cancel(cancel)
        .grace(Duration::from_secs(30))
        .no_capture()
        .on_line(&mut on_line)
        .run(&mut flatpak::host_detached(cmd))?;
    checked(&result, failure)
}

fn destination(paths: &DataPaths, id: &str, folder: &Path) -> Result<(PathBuf, Vec<String>)> {
    let mut cmd = ferestre(paths);
    cmd.args(["install", id]).arg(folder).arg("--json");
    let plan = output(cmd, 30, tr!("Invalid install path"))?;
    let dest = PathBuf::from(plan["destination"].as_str().unwrap_or_default());
    ensure!(
        plan["schema"] == 1 && plan["product_id"] == id && install_size::walkable(&dest, heronite_platform::dirs::home().as_deref()),
        "{}",
        tr!("Invalid install path")
    );
    let packages = serde_json::from_value(plan["content"].clone())?;
    Ok((dest, packages))
}

// Only the explicit install changes XODUS_GAMES_DIR. Run keeps the same
// per-player prefix and saves even when the game moves to a different drive.
fn content_dir(game: &Path, id: &str) -> PathBuf {
    game.with_file_name(format!(".heronite-{}", id.to_ascii_lowercase()))
}

fn manifest(paths: &DataPaths, id: &str) -> PathBuf {
    root(paths).join("content").join(format!("{id}.json"))
}

fn check_packages(id: &str, packages: &[String]) -> Result<()> {
    ensure!(
        packages.len() <= 128 && packages.iter().all(|p| xbox::valid_product_id(p) && !id.eq_ignore_ascii_case(p)),
        "{}",
        tr!("Invalid install path")
    );
    Ok(())
}

// The lock appears before Xodus reads the first block and remains after
// the temporary container is renamed, even if no record was written.
const STREAM_LOCK: &str = ".ferestre-streaming.lock";

fn partial_content(dir: &Path) -> bool {
    [STREAM_LOCK, ".xodus-streaming-tmp.msixvc"].iter().any(|name| dir.join(name).symlink_metadata().is_ok_and(|m| m.is_file()))
}

// Before the first block Xodus can leave just its empty lock. Ferestre
// refuses to install into such a folder. Preserve all data and active locks.
fn release_empty(dir: &Path, tag: &Path) -> std::io::Result<()> {
    if !tag.symlink_metadata()?.is_file() {
        return Ok(());
    }
    let mut lock = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.path() == tag {
            continue;
        }
        if entry.file_name() != STREAM_LOCK || !entry.file_type()?.is_file() || entry.metadata()?.len() != 0 {
            return Ok(());
        }
        lock = Some(entry.path());
    }
    if let Some(path) = lock {
        let file = fs::File::open(&path)?;
        if file.try_lock().is_err() {
            return Ok(());
        }
        fs::remove_file(path)?;
    }
    fs::remove_file(tag)
}

// A new install must stay inside the chosen library, including for games
// with a nested recipe. Never adopt another folder as a partial download.
fn inside(library: &Path, dir: &Path) -> bool {
    dir != library && dir.starts_with(library) && dir.ancestors().take_while(|p| *p != library).all(|p| !p.is_symlink())
}

/// A stale Ferestre record would take precedence over a later partial download
/// in another library. Forget only the record, never the game or its prefix.
fn forget_missing(file: &Path, id: &str) -> Result<()> {
    if let Some(row) = json_store::read::<Option<Record>>(file)? {
        ensure!(
            row.product_id.eq_ignore_ascii_case(id)
                && row.dir.is_absolute()
                && (!row.dir.try_exists()? || (!row.complete() && row.transfer().is_none())),
            "{}",
            tr!("Invalid install path")
        );
        fs::remove_file(file)?;
    }
    Ok(())
}

pub fn forget(paths: &DataPaths, app: &str) -> Result<()> {
    let _session = SESSION.try_read().map_err(|_| busy())?;
    let id = product(paths, app)?;
    forget_missing(&installed(paths, &id), &id)?;
    forget_missing(&pending(paths, &id), &id)?;
    refresh(paths, Vec::new())?;
    Ok(())
}

pub fn install(paths: &DataPaths, app: &str, folder: &Path, cancel: &Cancel, progress: &mut dyn FnMut(u64, u64, u64)) -> Result<()> {
    let _session = SESSION.try_read().map_err(|_| busy())?;
    ensure!(signed_in(paths), "{}", tr!("Sign in to Xbox in Stores and apps to play this game."));
    let id = product(paths, app)?;
    let invalid = tr!("Invalid install path");
    ensure!(folder.is_absolute() && folder.parent().is_some() && !folder.components().any(|c| c == Component::ParentDir), "{invalid}");
    let existing = record(paths, &id)?;
    ensure!(!existing.as_ref().is_some_and(|r| r.disconnected(paths)), "{}", tr!("Reconnect the drive where this game is installed."));
    let library = existing.as_ref().and_then(|r| r.library.as_deref());
    let target = existing.as_ref().map_or(folder, |r| library.unwrap_or(&r.dir));
    ensure_runtime(paths, &SystemNet, &|| cancel.is_requested(), existing.is_some() && library.is_none()).map_err(anyhow::Error::msg)?;
    let (dest, packages) = destination(paths, &id, target)?;
    let mounts = Mounts::current();
    let mut cache = MountCache::load(paths);
    let key = game_key(&id);
    let remembered = existing.as_ref().and_then(|_| cache.get(&key));
    ensure!(!is_path_storage_unavailable(&dest, remembered, &mounts), "{}", tr!("Reconnect the drive where this game is installed."));
    let pending = pending(paths, &id);
    let created = !dest.exists();
    let reservation = if let Some(row) = &existing {
        ensure!(dest == row.dir && !created && !dest.is_symlink() && library.is_none_or(|lib| inside(lib, &dest)), "{invalid}");
        row.reservation
    } else {
        ensure!(inside(target, &dest) && (created || fs::read_dir(&dest)?.next().is_none()), "{invalid}");
        forget_missing(&installed(paths, &id), &id)?;
        // Ferestre removes a folder it created on non-cancellation errors.
        // Reserve the planned folder so a network outage can be resumed.
        fs::create_dir_all(&dest)?;
        // The normal mount scan skips games until they are installed.
        cache.observe(&key, &dest, &mounts);
        cache.save(paths);
        let tag = getrandom::u64().map_err(|_| anyhow!("{invalid}"))?;
        json_store::write(&pending, &json!({"product_id": id, "dir": dest, "library": target, "reservation": tag}))?;
        Some(tag)
    };
    // Pin the directory during the transfer. A replacement at the same
    // path must never receive the original download's ownership marker.
    let handle = fs::File::open(&dest)?;
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
    let tag = reservation.map(|n| marker(&pinned, n));
    let mut cmd = ferestre(paths);
    if !packages.is_empty() {
        let dir = content_dir(&dest, &id);
        check_packages(&id, &packages)?;
        ensure!(!dir.is_symlink(), "{invalid}");
        for package in &packages {
            let child = dir.join(package.to_ascii_lowercase());
            ensure!(!child.is_symlink(), "{invalid}");
            if child.try_exists()? {
                let known = record(paths, package)?.is_some_and(|r| r.dir == child);
                ensure!(known || partial_content(&child) || fs::read_dir(&child)?.next().is_none(), "{invalid}");
            }
        }
        fs::create_dir_all(&dir)?;
        json_store::write(&manifest(paths, &id), &packages)?;
        cmd.env("XODUS_GAMES_DIR", dir);
    }
    cmd.args(["install", &id]).arg(target);
    let error = tr!("Could not install this Xbox game.");
    let first = tag.as_deref().filter(|_| existing.is_none());
    let start = first.map(|file| (file, format!(":: {id} -> {}", dest.display())));
    let result = transfer(cmd, cancel, error, start, progress);
    if let Some(file) = first.filter(|_| result.is_err()) {
        let _ = release_empty(&pinned, file);
    }
    let row = record(paths, &id)?;
    if row.as_ref().is_none_or(|r| r.library.is_none()) {
        if let Some(file) = tag {
            let _ = fs::remove_file(file);
        }
        let _ = fs::remove_file(pending);
    }
    // Ferestre records the game before it starts the companions. Keep
    // their manifest even if Play will have to finish the download.
    if result.is_err() && existing.is_none() && row.is_none() {
        // Only empty leaves. The helper owns all downloaded files.
        if created {
            let _ = fs::remove_dir(&dest);
        }
        if !packages.is_empty() && fs::remove_dir(content_dir(&dest, &id)).is_ok() {
            let _ = fs::remove_file(manifest(paths, &id));
        }
    }
    // Stopping a transfer can leave either a first install or an update incomplete.
    let snapshot = refresh(paths, Vec::new());
    result?;
    snapshot?;
    ensure!(row.is_some_and(|r| r.dir == dest && r.complete()), "{error}");
    Ok(())
}

pub fn uninstall(paths: &DataPaths, app: &str) -> Result<()> {
    let _session = SESSION.try_read().map_err(|_| busy())?;
    let id = product(paths, app)?;
    let invalid = tr!("Invalid install path");
    let game = sideload::find_game(paths, app)?.unwrap_or_default();
    let dir = game["install"]["install_path"].as_str().map(Path::new);
    let row = record(paths, &id)?.ok_or_else(|| anyhow!("{invalid}"))?;
    ensure!(
        Some(row.dir.as_path()) == dir
            && !row.dir.is_symlink()
            && (row.complete() || row.transfer().is_some())
            && row.library.as_deref().is_none_or(|lib| inside(lib, &row.dir)),
        "{invalid}"
    );
    ensure(paths, &SystemNet, &|| false).map_err(anyhow::Error::msg)?;
    let content = content_dir(&row.dir, &id);
    let packages: Vec<String> = json_store::read(&manifest(paths, &id))?;
    check_packages(&id, &packages)?;
    for package in packages {
        remove_content(paths, &package, &content)?;
    }
    remove(paths, &id, &row.dir, row.library.as_deref(), row.library.is_none())?;
    if manifest(paths, &id).is_file() {
        let _ = fs::remove_file(manifest(paths, &id));
        let _ = fs::remove_dir(content);
    }
    let _ = fs::remove_file(pending(paths, &id));
    refresh(paths, Vec::new())?;
    Ok(())
}

// Play can retry missing companions in the private games folder. Ferestre
// always prefers a record, so remove that copy before any other partial.
fn remove_content(paths: &DataPaths, id: &str, library: &Path) -> Result<()> {
    let name = id.to_ascii_lowercase();
    let dirs = [library.join(&name), root(paths).join("games").join(name)];
    let safe = |p: &Path| !p.is_symlink() && p.parent().is_some_and(|parent| !parent.is_symlink());
    let file = installed(paths, id);
    if let Some(r) = json_store::read::<Option<Record>>(&file)? {
        if !r.product_id.eq_ignore_ascii_case(id) || !dirs.contains(&r.dir) || !safe(&r.dir) {
            return Ok(());
        }
        if r.complete() || r.transfer().is_some() || partial_content(&r.dir) {
            remove(paths, id, &r.dir, r.dir.parent(), true)?;
        } else if !r.dir.try_exists()? {
            fs::remove_file(file)?;
        } else {
            return Ok(());
        }
    }
    for dir in dirs {
        if safe(&dir) {
            if partial_content(&dir) {
                remove(paths, id, &dir, dir.parent(), false)?;
            } else {
                let _ = fs::remove_dir(dir);
            }
        }
    }
    Ok(())
}

fn remove(paths: &DataPaths, id: &str, dir: &Path, library: Option<&Path>, recorded: bool) -> Result<()> {
    let command = |arg| {
        let mut cmd = ferestre(paths);
        if let Some(library) = library {
            cmd.env("XODUS_GAMES_DIR", library);
        }
        cmd.args(["uninstall", id, arg]);
        cmd
    };
    // Check exactly which files the helper will delete, including when it
    // has no installed record yet. Never request removal of a player's prefix.
    let error = tr!("Could not uninstall this Xbox game.");
    let plan = output(command("--json"), 30, error)?;
    ensure!(
        plan["schema"] == 1
            && plan["product_id"] == id
            && plan["directory"].as_str().map(Path::new) == Some(dir)
            && plan["removing_files"] == true
            && plan["removing_prefix"] == false
            && plan["had_record"] == recorded,
        "{}",
        tr!("Invalid install path")
    );
    let result = Run::new().no_capture().run(&mut flatpak::host(command("--yes")))?;
    checked(&result, error)?;
    ensure!(!dir.exists(), "{error}");
    Ok(())
}
