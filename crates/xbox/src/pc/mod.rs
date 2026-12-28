//! Xbox PC on Linux. Only the local client handles Microsoft credentials.
//! Its output may contain account details, so never include it in an error.

mod catalog;
mod install;
mod library;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::RwLock;
use std::time::Duration;

use anyhow::{anyhow, ensure, Result};
use heronite_data::proc::{Run, RunOutput};
use heronite_data::{json_store, DataPaths};
use heronite_i18n::tr;
use heronite_launch::net::SystemNet;
use heronite_launch::xbox::pc::{client, ensure, root};
use heronite_platform::flatpak;
use serde_json::{json, Value};

pub use catalog::Product;
pub use install::{forget, install, uninstall};
pub use library::{add, download_bytes, game_pass, restore, sync};

// A long-running transfer must keep the account it started with.
static SESSION: RwLock<()> = RwLock::new(());

fn busy() -> anyhow::Error {
    anyhow!(tr!("Wait for the Xbox operation to finish."))
}

fn roles(paths: &DataPaths) -> PathBuf {
    root(paths).join("config/ferestre/account-roles.json")
}

fn valid_profile(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn profile(paths: &DataPaths) -> Option<String> {
    let roles = json_store::read_value(&roles(paths)).ok()?;
    let id = roles["store"].as_str()?;
    (valid_profile(id) && roles["player"] == id).then(|| id.to_owned())
}

pub fn signed_in(paths: &DataPaths) -> bool {
    profile(paths).is_some()
}

/// Read the display name without starting a helper or unlocking the keyring.
pub fn gamertag(paths: &DataPaths) -> Option<String> {
    let id = profile(paths)?;
    let info = json_store::read_value(&root(paths).join("profiles").join(format!("{id}.json"))).unwrap_or_default();
    Some(info["label"].as_str().unwrap_or_default().to_owned())
}

fn checked(result: &RunOutput, error: &str) -> Result<()> {
    ensure!(result.code != Some(127), "{} · WebKitGTK 4.1, GTK 3, libsoup 3, OpenSSL 3, D-Bus", tr!("Linux libraries are missing"));
    ensure!(result.success(), "{error}");
    Ok(())
}

fn output(command: Command, seconds: u64, error: &str) -> Result<Value> {
    let result = Run::new().timeout(Duration::from_secs(seconds)).run(&mut flatpak::host(command))?;
    checked(&result, error)?;
    if let Ok(doc) = serde_json::from_slice(&result.stdout) {
        return Ok(doc);
    }
    // add-account can print status lines before the final profile.
    let row = result.stdout.rsplit(|&c| c == b'\n').find(|line| !line.iter().all(u8::is_ascii_whitespace));
    row.and_then(|line| serde_json::from_slice(line).ok()).ok_or_else(|| anyhow!("{error}"))
}

pub fn sign_in(paths: &DataPaths) -> Result<String> {
    let _session = SESSION.try_write().map_err(|_| busy())?;
    if let Some(label) = gamertag(paths) {
        return Ok(label);
    }
    ensure(paths, &SystemNet, &|| false).map_err(anyhow::Error::msg)?;
    let mut cmd = client(paths);
    cmd.arg("add-account");
    let error = tr!("Xbox sign-in failed. Check that your keyring is unlocked.");
    let reply = output(cmd, 600, error)?;
    let id = reply["profile"]["id"].as_str().unwrap_or_default();
    // Xodus can save a valid account without a gamertag. Keep it
    // selectable so the user can still sign out and clear its credentials.
    let label = reply["profile"]["label"].as_str().unwrap_or_default();
    ensure!(valid_profile(id), "{error}");
    // Ferestre shares the current game with friends by default. This sign-in
    // grants no permission for the launcher to publish that information.
    let roles = roles(paths);
    let prefs = json_store::update_value(&roles.with_file_name("presence.json"), |prefs| {
        ensure!(prefs.is_object() && (prefs["players"].is_null() || prefs["players"].is_object()), "{error}");
        prefs["schema"] = json!(1);
        prefs["players"][id] = json!({"share_games": false});
        Ok(())
    });
    // A new sign-in must never attach to a service left by a previous session.
    let generation = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default().unsigned_abs();
    if let Err(e) = prefs.and_then(|_| json_store::write(&roles, &json!({"store": id, "player": id, "generation": generation}))) {
        // Avoid leaving a successful login with no way to sign out in the app.
        logout(paths, id)?;
        return Err(e);
    }
    Ok(label.to_owned())
}

fn logout(paths: &DataPaths, id: &str) -> Result<()> {
    let mut cmd = client(paths);
    cmd.args(["--profile", id, "logout"]);
    let result = Run::new().timeout(Duration::from_secs(30)).no_capture().run(&mut flatpak::host(cmd))?;
    checked(&result, tr!("Could not sign out of Xbox. Check that your keyring is unlocked."))
}

pub fn sign_out(paths: &DataPaths) -> Result<()> {
    let _session = SESSION.try_write().map_err(|_| busy())?;
    if let Some(id) = profile(paths) {
        ensure(paths, &SystemNet, &|| false).map_err(anyhow::Error::msg)?;
        logout(paths, &id)?;
        // Keep the profile's save namespace for a future sign-in.
        fs::remove_file(roles(paths))?;
    }
    Ok(())
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests;
