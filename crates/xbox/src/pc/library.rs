use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{anyhow, ensure, Result};
use heronite_data::install_health::{MountCache, Mounts};
use heronite_data::models::{LocalGameMeta, LocalMetaFile};
use heronite_data::removed_games::{self, Origin, RemovedGame};
use heronite_data::store_libraries::Source;
use heronite_data::{install_size, json_store, xbox, DataPaths};
use heronite_i18n::tr;
use heronite_launch::net::SystemNet;
use heronite_launch::xbox::pc::{ensure, ferestre, root, INSTALLED, PENDING};
use serde::Deserialize;

use super::{busy, catalog, output, signed_in, Product, SESSION};
use crate::collection::{self, Report};
use crate::XboxGame;

pub fn download_bytes(meta: &LocalGameMeta) -> Option<u64> {
    meta.extra.get(collection::DOWNLOAD_BYTES)?.as_u64()
}

fn market() -> String {
    ["LC_ALL", "LC_MONETARY", "LANG"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find_map(|s| {
            let region = s.split_once('_')?.1.split(['.', '@']).next()?;
            (region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic())).then(|| region.to_ascii_uppercase())
        })
        .unwrap_or_else(|| "US".into())
}

pub fn game_pass() -> Result<Vec<Product>> {
    catalog::game_pass(&market(), heronite_i18n::current().code())
}

fn account(paths: &DataPaths) -> Result<Vec<Product>> {
    ensure(paths, &SystemNet, &|| false).map_err(anyhow::Error::msg)?;
    let mut cmd = ferestre(paths);
    cmd.args(["library", "--json"]);
    let error = tr!("Could not read your Xbox library. Check your connection and sign in again.");
    let doc = output(cmd, 120, error)?;
    ensure!(doc["schema"] == 1 && doc["source"] == "collections", "{error}");
    let ids: Vec<_> = doc["titles"]
        .as_array()
        .ok_or_else(|| anyhow!("{error}"))?
        .iter()
        .filter_map(|row| {
            let e = &row["entitlement"];
            let id = row["product_id"].as_str()?;
            (e["status"] == "Active" && matches!(e["product_type"].as_str(), Some("Game" | "Application")) && xbox::valid_product_id(id))
                .then(|| id.to_owned())
        })
        .collect();
    catalog::products(ids, &market(), heronite_i18n::current().code()).map_err(|_| anyhow!("{error}"))
}

#[derive(Deserialize)]
pub(super) struct Record {
    pub product_id: String,
    pub dir: PathBuf,
    installed_at: Option<String>,
    package_version: Option<String>,
    /// Only a first download has this Heronite record. Ferestre writes
    /// its own install record after a successful transfer.
    pub library: Option<PathBuf>,
    pub reservation: Option<u64>,
}

// Device and inode numbers can both change when a removable disk is
// mounted again. The private record and the folder must carry the same tag.
pub(super) fn marker(dir: &Path, tag: u64) -> PathBuf {
    dir.join(format!(".heronite-xbox-{tag:016x}"))
}

pub(super) fn game_key(id: &str) -> String {
    format!("sideload_xbox_pc_{}", id.to_ascii_lowercase())
}

impl Record {
    pub fn disconnected(&self, paths: &DataPaths) -> bool {
        // Unmounting can expose an empty directory at the identical path.
        if self.dir.is_dir() && (self.transfer().is_some() || self.complete()) {
            return false;
        }
        let cache = MountCache::load(paths);
        Mounts::current().unmounted_hint(&self.dir, cache.get(&game_key(&self.product_id))).is_some()
    }

    pub fn transfer(&self) -> Option<&'static str> {
        if self.library.is_some() {
            let file = marker(&self.dir, self.reservation?);
            if !file.symlink_metadata().is_ok_and(|m| m.is_file()) {
                return None;
            }
            // Xodus can finish just before Ferestre is interrupted. Retry
            // through the client to verify the files and register the game.
            if self.dir.join(".xodus-streaming.msixvc").is_file() {
                return Some("resume");
            }
        }
        if self.dir.join(".ferestre-update-incomplete-v1").symlink_metadata().is_ok()
            || self.dir.join(".xodus-streaming-tmp.msixvc").is_file()
        {
            return Some("resume");
        }
        // A first download can fail before writing its resume marker.
        self.library.is_some().then_some("cleanup")
    }

    pub fn complete(&self) -> bool {
        self.library.is_none() && self.transfer().is_none() && xbox::pc_game_files(&self.dir)
    }
}

pub(super) fn pending(paths: &DataPaths, id: &str) -> PathBuf {
    root(paths).join(PENDING).join(format!("{}.json", id.to_ascii_uppercase()))
}

pub(super) fn installed(paths: &DataPaths, id: &str) -> PathBuf {
    root(paths).join(INSTALLED).join(format!("{}.json", id.to_ascii_uppercase()))
}

/// Only look up validated Collection IDs. The helper also records DLC and
/// directories that have been moved or left by an interrupted update.
pub(super) fn record(paths: &DataPaths, id: &str) -> Result<Option<Record>> {
    ensure!(xbox::valid_product_id(id), "Invalid Xbox product ID");
    for (file, first) in [(installed(paths, id), false), (pending(paths, id), true)] {
        let Some(r) = json_store::read::<Option<Record>>(&file)? else { continue };
        ensure!(
            r.product_id.eq_ignore_ascii_case(id)
                && install_size::walkable(&r.dir, heronite_platform::dirs::home().as_deref())
                && r.library.is_some() == first
                && r.library.as_ref().is_none_or(|lib| lib.parent().is_some() && r.dir != *lib && r.dir.starts_with(lib)),
            "{}",
            tr!("Invalid install path")
        );
        if r.transfer().is_some() || r.complete() || r.disconnected(paths) {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

type Snapshot = (Report, Vec<XboxGame>);

/// Refresh installations even offline. A missing entitlement or expired
/// subscription never takes an existing user's game out of the Collection.
pub fn sync(paths: &DataPaths, online: bool) -> Result<Snapshot> {
    if online && !Source::Xbox.enabled(paths) {
        return Ok(Snapshot::default());
    }
    if online && signed_in(paths) {
        let _session = SESSION.try_read().map_err(|_| busy())?;
        let games = account(paths)?;
        // The user may have turned off reading while the request ran.
        if !Source::Xbox.enabled(paths) {
            return Ok(Snapshot::default());
        }
        return refresh(paths, games);
    }
    refresh(paths, Vec::new())
}

/// A single game the user chose in Game Pass.
pub fn add(paths: &DataPaths, product: Product) -> Result<Snapshot> {
    if !Source::Xbox.enabled(paths) {
        return Ok(Snapshot::default());
    }
    restore(paths, product)
}

/// A manual restore stays local and works even when store reading is off.
pub fn restore(paths: &DataPaths, mut product: Product) -> Result<Snapshot> {
    ensure!(xbox::valid_product_id(&product.id) && !product.name.trim().is_empty(), "Invalid Xbox product");
    product.id.make_ascii_uppercase();
    let app_name = collection::app_name(&format!("pc_{}", product.id));
    removed_games::release(paths, &RemovedGame { app_name, origin: Origin::Xbox, title: None })?;
    refresh(paths, vec![product])
}

pub(super) fn refresh(paths: &DataPaths, additions: Vec<Product>) -> Result<Snapshot> {
    // A background scan and a completed transfer can each produce a full
    // snapshot. Serialize just the local read and write, never the download.
    static SYNC: Mutex<()> = Mutex::new(());
    let _lock = SYNC.lock().unwrap_or_else(|e| e.into_inner());
    let metas: LocalMetaFile = json_store::read(&paths.local_meta())?;
    let mut games = BTreeMap::<String, Product>::new();
    for (app, meta) in &metas.games {
        if let Some(id) = xbox::product_id(meta).filter(|_| *app == meta.app_name) {
            games.insert(id.to_owned(), Product { id: id.into(), name: meta.title.clone(), ..Default::default() });
        }
    }
    for mut product in additions {
        if let Some(existing) = games.get(&product.id).filter(|g| !g.name.is_empty()) {
            product.name.clone_from(&existing.name);
        }
        games.insert(product.id.clone(), product);
    }
    if games.is_empty() {
        return Ok(Snapshot::default());
    }
    let mut rows = Vec::with_capacity(games.len());
    for product in games.into_values() {
        let mut game = XboxGame {
            family: format!("pc_{}", product.id),
            title: product.name,
            cover: product.cover,
            download_bytes: product.bytes,
            ..Default::default()
        };
        let record = record(paths, &product.id).unwrap_or_else(|_| {
            log::warn!("Ignoring invalid Xbox install record for {}", product.id);
            None
        });
        if let Some(r) = record {
            game.transfer = r.transfer().or_else(|| r.library.is_some().then_some("offline"));
            game.folder = r.dir;
            game.package = r.installed_at.or(r.package_version).unwrap_or_default();
        }
        game.store_id = Some(product.id);
        rows.push(game);
    }
    let report = collection::sync_games(paths, &rows, &metas, true)?;
    rows.retain(XboxGame::installed);
    Ok((report, rows))
}
