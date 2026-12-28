//! Xbox PC on Linux. Ferestre owns the Store session, the game's prefix and its compatible Proton build.

use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use heronite_data::models::{GameInfo, LocalGameMeta};
use heronite_data::{proc::Run, temps, xbox, DataPaths};
use heronite_i18n::tr;
use heronite_platform::flatpak;

use crate::env::{build_wrappers, setup_env_vars, wine_display_and_input};
use crate::legendary_install::sha256_of;
use crate::net::{self, Cancel, Net, CANCELLED};
use crate::plan::{LaunchPlan, PlanContext, PrepSpec, ProcessPlan};
use crate::probe::Probe;
use crate::procs::{Procs, Sig};
use crate::settings::{GameSettings, WineVersion};

const RELEASE: &str = "ferestre-0.1.37";
const URL: &str = "https://github.com/icex/ferestre/releases/download/v0.1.37/ferestre-0.1.37-x86_64.tar.zst";
const SHA256: &str = "070e5fbc401c770813a3326a68d3cd863e8adb6d32f4dd0534caddacafd3fe8a";
const BIN: &str = "usr/bin/ferestre";
const CLIENT: &str = "usr/lib/ferestre/client/xodus-cli";
const REQUIRED: [&str; 4] = [BIN, CLIENT, "usr/lib/ferestre/client/xodus-service", "usr/lib/ferestre/scripts/proton-wine-shim.sh"];
const MIN_RUNTIME: &[u64] = &[11, 0, 20261223, 1];
const RUNTIME_VARS: [&str; 5] = ["PROTONPATH", "WINEPREFIX", "STEAM_COMPAT_DATA_PATH", "APPDIR", "APPIMAGE"];
pub const PENDING: &str = "pending";
pub const INSTALLED: &str = "state/ferestre/installed";

// XDG paths must be absolute, even with a relative HERONITE_DATA_DIR and a different working directory.
fn tools(paths: &DataPaths) -> PathBuf {
    let dir = paths.tools_dir();
    std::path::absolute(&dir).unwrap_or(dir)
}

/// Stable across tool upgrades, separate from a standalone Ferestre installation.
pub fn root(paths: &DataPaths) -> PathBuf {
    tools(paths).join("xbox")
}

fn ready(dir: &Path) -> bool {
    REQUIRED.iter().all(|file| {
        let path = dir.join(file);
        path.symlink_metadata().is_ok_and(|m| heronite_platform::fs::is_executable(&path, &m))
    })
}

fn setup_error(error: impl ToString) -> String {
    if error.to_string() == CANCELLED {
        CANCELLED.into()
    } else {
        tr!("Could not prepare Xbox for Linux. Check your connection and try again.").into()
    }
}

/// Another Heronite process may be downloading the same tool. Keep the wait cancellable.
fn install_lock(paths: &DataPaths, cancel: Cancel) -> Result<fs::File, String> {
    if !cfg!(target_arch = "x86_64") {
        return Err("Xbox PC requires x86-64 Linux".into());
    }
    let state = root(paths);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&state).map_err(setup_error)?;
    let lock = fs::File::options().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(&state).map_err(setup_error)?;
    while !cancel() {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(100)),
            Err(fs::TryLockError::Error(e)) => return Err(setup_error(e)),
        }
    }
    Err(CANCELLED.into())
}

/// Publish the complete, verified tree in one rename.
pub fn ensure(paths: &DataPaths, net: &dyn Net, cancel: Cancel) -> Result<(), String> {
    // Installing Proton holds this lock for the entire download. A
    // published client can already read the library or remove a game.
    if cfg!(target_arch = "x86_64") && root(paths).symlink_metadata().is_ok_and(|m| m.is_dir()) && ready(&tools(paths).join(RELEASE)) {
        return Ok(());
    }
    let _lock = install_lock(paths, cancel)?;
    ensure_helper(paths, net, cancel)
}

fn ensure_helper(paths: &DataPaths, net: &dyn Net, cancel: Cancel) -> Result<(), String> {
    let target = tools(paths).join(RELEASE);
    if ready(&target) {
        return Ok(());
    }
    let staging = temps::unique_tmp_path(&target);
    fs::DirBuilder::new().mode(0o700).create(&staging).map_err(setup_error)?;
    let result = (|| {
        let file = staging.join("ferestre.tar.zst");
        net.download_within(URL, &file, cancel, Duration::from_secs(300)).map_err(setup_error)?;
        if sha256_of(&file).map_err(setup_error)? != SHA256 {
            return Err(tr!("The downloaded file does not match its signature").into());
        }
        net::extract_tar(&file, &staging, 0, cancel).map_err(setup_error)?;
        let tree = staging.join(RELEASE);
        if !ready(&tree) {
            return Err(setup_error("Incomplete Ferestre package"));
        }
        if cancel() {
            return Err(CANCELLED.into());
        }
        if target.exists() {
            fs::rename(&target, staging.join("incomplete")).map_err(setup_error)?;
        }
        fs::rename(tree, target).map_err(setup_error)
    })();
    let _ = fs::remove_dir_all(staging);
    result
}

/// Ferestre identifies managed releases by directory name. Proton's own version file can lag behind.
pub fn runtime(paths: &DataPaths) -> Option<PathBuf> {
    fs::read_dir(root(paths).join("state/ferestre/runtimes"))
        .ok()?
        .flatten()
        .filter_map(|dir| {
            let name = dir.file_name();
            let name = name.to_str()?;
            // As in Ferestre's release_version and compare_versions, e.g. 11.0.20261228-10.
            if !name.starts_with(|c: char| c.is_ascii_alphanumeric())
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                || name.contains(".installing")
            {
                return None;
            }
            let version = name
                .split(|c: char| !c.is_ascii_digit())
                .filter(|part| !part.is_empty())
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            (version.as_slice() >= MIN_RUNTIME
                && dir.file_type().ok()?.is_dir()
                && dir.path().join("proton").symlink_metadata().ok()?.is_file())
            .then(|| (version, dir.path()))
        })
        .max()
        .map(|(_, path)| path)
}

/// Only an explicit update checks for a newer release when the installed one is sufficient.
pub fn ensure_runtime(paths: &DataPaths, net: &dyn Net, cancel: Cancel, update: bool) -> Result<(), String> {
    let _lock = install_lock(paths, cancel)?;
    ensure_helper(paths, net, cancel)?;
    let installed = runtime(paths).is_some();
    if installed && !update {
        return Ok(());
    }
    let mut cmd = ferestre(paths);
    cmd.arg("install-runtime").env("FERESTRE_GUI_CANCELLATION", "1");
    let result = Run::new().cancel_by_eof().poll(cancel).grace(Duration::from_secs(30)).no_capture().run(&mut flatpak::host_detached(cmd));
    if cancel() || result.as_ref().is_ok_and(|r| r.aborted) {
        return Err(CANCELLED.into());
    }
    if (installed || result.is_ok_and(|r| r.success())) && runtime(paths).is_some() {
        return Ok(());
    }
    Err(tr!("Could not install Proton for Xbox.").into())
}

pub(crate) fn needs_setup(paths: &DataPaths) -> bool {
    !ready(&tools(paths).join(RELEASE)) || runtime(paths).is_none()
}

fn reserved(key: &str) -> bool {
    key.starts_with("XODUS_") || key.starts_with("FERESTRE_") || key.starts_with("XGR_") || RUNTIME_VARS.contains(&key)
}

fn tool(paths: &DataPaths, bin: &str, game: Option<&crate::plan::Command>) -> Command {
    let runner = crate::nixos::runner(&crate::probe::SystemProbe, None, bin);
    let mut words = match game {
        Some(game) => std::iter::once(&game.program).chain(&game.args).map(String::as_str).collect(),
        None => vec![bin],
    };
    if let Some(runner) = &runner {
        if let Some(at) = words.iter().rposition(|arg| *arg == bin) {
            words.insert(at, runner);
        }
    }
    let state = root(paths);
    let lib = tools(paths).join(RELEASE).join("usr/lib/ferestre");
    let mut cmd = Command::new(words[0]);
    cmd.args(&words[1..]);
    for (key, _) in std::env::vars_os().filter(|(key, _)| reserved(&key.to_string_lossy())) {
        cmd.env_remove(key);
    }
    // Host variables are not necessarily visible inside the Flatpak.
    if flatpak::active() {
        for key in [
            "FERESTRE_ACCOUNT_ROLES",
            "XODUS_ACCOUNT_PROFILE",
            "XODUS_STORE_PROFILE",
            "XODUS_PLAYER_PROFILE",
            "XODUS_PROTON_DIR",
            "XODUS_RUNTIME_DIR",
            "XODUS_XVD_KEY_AUTOFETCH",
            "XGR_XUID",
        ]
        .into_iter()
        .chain(RUNTIME_VARS)
        {
            cmd.env_remove(key);
        }
    }
    cmd.current_dir(&state)
        .env("XDG_CONFIG_HOME", state.join("config"))
        .env("XDG_DATA_HOME", state.join("data"))
        .env("XDG_STATE_HOME", state.join("state"))
        .env("XDG_CACHE_HOME", state.join("cache"))
        .env("XODUS_XVD_KEY_DIR", state.join("data/xodus/xvd-key"))
        .env("XODUS_PROFILE_DIR", state.join("profiles"))
        .env("XODUS_GAMES_DIR", state.join("games"))
        .env("XODUS_REQUIRE_SIGNED_PACKAGE", "1")
        .env("XODUS_CLI_DIR", lib.join("client"))
        .env("XODUS_REPO_DIR", &lib)
        .env("FERESTRE_TITLES", lib.join("titles"))
        .env("FERESTRE_SCRIPTS_DIR", lib.join("scripts"));
    cmd
}

pub fn ferestre(paths: &DataPaths) -> Command {
    tool(paths, &tools(paths).join(RELEASE).join(BIN).to_string_lossy(), None)
}

pub fn client(paths: &DataPaths) -> Command {
    tool(paths, &tools(paths).join(RELEASE).join(CLIENT).to_string_lossy(), None)
}

/// During Play, Ferestre can retry a missing companion before it installs
/// signal handlers. Its downloader has its own process group. Stop only
/// these two programs carrying this launch's marker, never the Xbox service.
pub(crate) fn request_stop(procs: &dyn Procs, bin: &str, key: &str, mark: &str, sig: Sig) -> bool {
    let bin = Path::new(bin);
    let Some(tree) = bin.ancestors().nth(3).filter(|dir| dir.join(BIN) == bin) else { return false };
    let client = tree.join(CLIENT);
    if flatpak::active() {
        // The sandbox cannot see host PIDs. Pass data as arguments and only retry a definite miss.
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            r#"
            status=3
            for p in /proc/[0-9]*; do
                [ "$p/exe" -ef "$1" ] || { [ "$p/exe" -ef "$4" ] && grep -zFxq streaming "$p/cmdline"; } || continue
                grep -zFxq -- "$2" "$p/environ" || continue
                kill "$3" "${p##*/}" && status=0
            done
            exit "$status"
        "#,
            "sh",
        ])
        .arg(bin)
        .arg(format!("{key}={mark}"))
        .arg(if sig == Sig::Term { "-TERM" } else { "-KILL" })
        .arg(client);
        return !Run::new().timeout(Duration::from_secs(2)).no_capture().run(&mut flatpak::host(cmd)).is_ok_and(|out| out.code == Some(3));
    }
    let mut found = false;
    for target in [bin, &client] {
        let path = target.canonicalize().unwrap_or_else(|_| target.to_path_buf());
        for pid in procs.chosen_pids(&path) {
            if procs.env_var(pid, key).as_deref() != Some(mark) || !procs.program_path(pid).is_some_and(|p| Path::new(&p) == path) {
                continue;
            }
            if target == client
                && !fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|args| args.split(|&b| b == 0).nth(1) == Some(b"streaming"))
            {
                continue;
            }
            procs.signal(pid, sig);
            found = true;
        }
    }
    found
}

/// Resolve NixOS's runner after the binary exists, and pass the session mark through Flatpak to the host.
pub(crate) fn launch_command(paths: &DataPaths, bin: &str, game: &crate::plan::Command) -> crate::plan::Command {
    let mut cmd = tool(paths, bin, Some(game));
    let allowed = |key: &str| key == "FERESTRE_NO_KEEP_AWAKE" || (!reserved(key) && !key.starts_with("XDG_") && key != "HOME");
    cmd.envs(game.env.iter().filter(|(k, _)| allowed(k)));
    if let Some(dir) = runtime(paths) {
        cmd.env("XODUS_PROTON_DIR", dir);
    }
    let cmd = flatpak::host_detached(cmd);
    let mut plan = crate::plan::Command {
        program: cmd.get_program().to_string_lossy().into_owned(),
        cwd: cmd.get_current_dir().map(|p| p.to_string_lossy().into_owned()),
        ..Default::default()
    };
    for (key, value) in cmd.get_envs() {
        let key = key.to_string_lossy().into_owned();
        if let Some(value) = value {
            plan.env.insert(key, value.to_string_lossy().into_owned());
        } else {
            plan.args.extend(["-u".into(), key]);
        }
    }
    // A launch plan can only set variables. Preserve removals through env -u on native Linux.
    if !plan.args.is_empty() {
        plan.args.push(std::mem::replace(&mut plan.program, "/usr/bin/env".into()));
    }
    plan.args.extend(cmd.get_args().map(|s| s.to_string_lossy().into_owned()));
    plan
}

/// The Vulkan extensions in Flatpak live at paths that don't exist on
/// the host. Resolve the wrappers once on the side that runs Proton.
struct HostTools<'a> {
    local: &'a dyn Probe,
    bins: String,
}

impl Probe for HostTools<'_> {
    fn which(&self, name: &str) -> Option<String> {
        self.bins.lines().find(|p| p.starts_with('/') && Path::new(p).file_name() == Some(name.as_ref())).map(str::to_owned)
    }
    fn gamescope_is_old(&self, bin: &str) -> bool {
        let mut cmd = Command::new(bin);
        cmd.arg("--help");
        Run::new()
            .timeout(Duration::from_secs(2))
            .run(&mut flatpak::host(cmd))
            .is_ok_and(|out| !out.stdout_text().contains("-F, --filter") && !out.stderr_text().contains("-F, --filter"))
    }
    fn exists(&self, path: &str) -> bool {
        self.local.exists(path)
    }
    fn read_head(&self, path: &str, n: usize) -> Option<Vec<u8>> {
        self.local.read_head(path, n)
    }
    fn list_dir(&self, path: &str) -> Vec<String> {
        self.local.list_dir(path)
    }
    fn env_var(&self, key: &str) -> Option<String> {
        self.local.env_var(key)
    }
    fn home(&self) -> String {
        self.local.home()
    }
    fn steam_roots(&self) -> Vec<PathBuf> {
        self.local.steam_roots()
    }
    fn steam_system_roots(&self) -> Vec<PathBuf> {
        self.local.steam_system_roots()
    }
}

pub(crate) fn build(ctx: &PlanContext, probe: &dyn Probe, game: &GameInfo, meta: &LocalGameMeta, settings: &GameSettings) -> LaunchPlan {
    let Some(id) = xbox::product_id(meta).filter(|_| cfg!(target_arch = "x86_64") && meta.app_name == game.app_name) else {
        return LaunchPlan::Unavailable(tr!("This game has no launch method").into());
    };
    let Some(dir) = game.install.install_path.as_deref().filter(|d| game.is_installed && probe.exists(d)) else {
        return LaunchPlan::Unavailable(tr!("The game is not installed").into());
    };
    let paths = &ctx.paths;
    let bin = tools(paths).join(RELEASE).join(BIN).to_string_lossy().into_owned();
    if !probe.exists(&root(paths).join("config/ferestre/account-roles.json").to_string_lossy()) {
        return LaunchPlan::Unavailable(tr!("Sign in to Xbox in Stores and apps to play this game.").into());
    }
    // Detect compatible wrappers and frame limiters as Proton, leaving the runtime and prefix to Ferestre.
    let settings = &GameSettings {
        wine_version: WineVersion { kind: "proton".into(), ..Default::default() },
        steam_runtime: None,
        ..settings.clone()
    };
    let host;
    let probe = if flatpak::active()
        && (settings.show_mangohud || settings.use_game_mode || settings.gamescope.enable_upscaling || settings.fps_limit.limit > 0)
    {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", r#"for tool in mangohud mangoapp gamescope gamemoderun; do command -v "$tool"; done"#]);
        let bins = Run::new().timeout(Duration::from_secs(2)).run(&mut flatpak::host(cmd)).map(|out| out.stdout_text()).unwrap_or_default();
        host = HostTools { local: probe, bins };
        &host as &dyn Probe
    } else {
        probe
    };
    let wp = build_wrappers(settings, probe, None);
    if let Some(error) = wp.error {
        return LaunchPlan::Unavailable(tr!("Launch aborted: {error}", error));
    }
    let mut env = setup_env_vars(settings, Some(dir), probe);
    wine_display_and_input(&mut env, settings, probe);
    if !settings.keep_awake {
        env.insert("FERESTRE_NO_KEEP_AWAKE".into(), "1".into());
    }
    let mut args = wp.wrappers;
    args.extend([bin.clone(), "run".into(), id.into()]);
    LaunchPlan::Native(ProcessPlan {
        command: crate::plan::Command { program: args.remove(0), args, env, cwd: None },
        prep: PrepSpec { ferestre: Some(bin), ..Default::default() },
        notes: wp.notes,
        ..Default::default()
    })
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use crate::net::FakeNet;
    use crate::plan::build_plan_with_settings;
    use crate::probe::FakeProbe;
    use serde_json::json;

    #[test]
    fn both_commands_use_the_bundled_tools_and_a_private_working_directory() {
        let paths = DataPaths::at("relative data");
        let state = root(&paths);
        assert!(state.is_absolute());
        for (cmd, name) in [(ferestre(&paths), BIN), (client(&paths), CLIENT)] {
            assert_eq!(cmd.get_program(), tools(&paths).join(RELEASE).join(name));
            assert_eq!(cmd.get_current_dir(), Some(state.as_path()));
            assert_eq!(cmd.get_args().len(), 0);
            let env = cmd.get_envs().collect::<std::collections::HashMap<_, _>>();
            for (key, dir) in [
                ("XDG_CONFIG_HOME", "config"),
                ("XDG_DATA_HOME", "data"),
                ("XDG_STATE_HOME", "state"),
                ("XDG_CACHE_HOME", "cache"),
                ("XODUS_XVD_KEY_DIR", "data/xodus/xvd-key"),
                ("XODUS_PROFILE_DIR", "profiles"),
                ("XODUS_GAMES_DIR", "games"),
            ] {
                assert_eq!(env[std::ffi::OsStr::new(key)], Some(state.join(dir).as_os_str()));
            }
        }
    }

    #[test]
    fn stop_also_finds_a_streaming_worker_after_its_supervisor_exits() {
        use crate::procs::SystemProcs;
        use std::os::unix::process::ExitStatusExt;
        use std::process::Stdio;

        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join(BIN);
        let client = temp.path().join(CLIENT);
        fs::create_dir_all(client.parent().unwrap()).unwrap();
        fs::copy("/bin/sh", &client).unwrap();
        for action in ["streaming", "library"] {
            fs::write(temp.path().join(action), "read line").unwrap();
        }
        let spawn = |action: &str, mark: &str| {
            let mut cmd = Command::new(&client);
            cmd.current_dir(temp.path()).arg(action).env("HERONITE_SESSION", mark).stdin(Stdio::piped());
            heronite_data::proc::spawn(&mut cmd).unwrap()
        };
        let mut ours = spawn("streaming", "ours");
        let mut other = spawn("streaming", "another");
        let mut library = spawn("library", "ours");
        assert!(request_stop(&SystemProcs, bin.to_str().unwrap(), "HERONITE_SESSION", "ours", Sig::Term));
        assert_eq!(ours.wait().unwrap().signal(), Some(libc::SIGTERM));
        for child in [&mut library, &mut other] {
            assert_eq!(child.wait().unwrap().signal(), None);
        }
    }

    #[test]
    fn flatpak_uses_only_launch_tools_available_on_the_host() {
        let local = FakeProbe::new("/home/player")
            .with_bin("mangohud", "/usr/lib/extensions/vulkan/MangoHud/bin/mangohud")
            .with_bin("gamescope", "/usr/lib/extensions/vulkan/gamescope/bin/gamescope");
        let host = HostTools { local: &local, bins: "/usr/bin/mangohud\n/usr/local/bin/gamemoderun\n".into() };
        let settings = GameSettings { show_mangohud: true, use_game_mode: true, ..Default::default() };
        assert_eq!(build_wrappers(&settings, &host, None).wrappers, ["/usr/bin/mangohud", "--dlsym", "/usr/local/bin/gamemoderun"]);
        assert!(host.which("gamescope").is_none());
        assert!(host.which("mangoapp").is_none());
    }

    #[test]
    fn a_cancelled_or_unverified_download_never_becomes_the_helper() {
        let temp = tempfile::tempdir().unwrap();
        let paths = DataPaths::at(temp.path());
        let bad = FakeNet::online().with_file(URL, b"wrong release".to_vec());
        assert_eq!(ensure(&paths, &bad, &|| true).unwrap_err(), CANCELLED);
        assert_eq!(ensure(&paths, &bad, &|| false).unwrap_err(), tr!("The downloaded file does not match its signature"));
        assert_eq!(bad.requests(), [URL]);
        assert_eq!(fs::read_dir(paths.tools_dir()).unwrap().count(), 1);
        assert!(root(&paths).is_dir());
    }

    #[test]
    fn runtime_repairs_old_installs_and_only_checks_for_updates_when_asked() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let paths = DataPaths::at(temp.path());
        let net = FakeNet::offline();
        let base = root(&paths).join("state/ferestre/runtimes");
        for v in ["11.0.20261223.0", ".12.0.20261225.1", "12.0.1.installing", "12.0.1.installing-345", "bad version 12.0.2"] {
            fs::create_dir_all(base.join(v)).unwrap();
            fs::write(base.join(v).join("proton"), "").unwrap();
        }
        fs::create_dir_all(base.join("12.0.1")).unwrap();
        assert!(runtime(&paths).is_none());
        for bin in REQUIRED {
            let file = tools(&paths).join(RELEASE).join(bin);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(
                &file,
                r#"#!/bin/sh
set -eu
test "$1" = install-runtime
test "$FERESTRE_GUI_CANCELLATION" = 1
test "$XODUS_REQUIRE_SIGNED_PACKAGE" = 1
echo called >> calls
test ! -e offline
dest="$XDG_STATE_HOME/ferestre/runtimes/11.0.20261223.1"
mkdir -p "$dest"
touch "$dest/proton"
"#,
            )
            .unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert!(needs_setup(&paths));
        ensure_runtime(&paths, &net, &|| false, false).unwrap();
        assert_eq!(runtime(&paths), Some(base.join("11.0.20261223.1")));
        assert!(!needs_setup(&paths));
        // A library read doesn't queue behind the runtime installer.
        let lock = install_lock(&paths, &|| false).unwrap();
        let start = std::time::Instant::now();
        ensure(&paths, &net, &|| start.elapsed() > Duration::from_secs(1)).unwrap();
        drop(lock);
        fs::write(root(&paths).join("offline"), "").unwrap();
        ensure_runtime(&paths, &net, &|| false, false).unwrap();
        assert_eq!(fs::read_to_string(root(&paths).join("calls")).unwrap(), "called\n");
        ensure_runtime(&paths, &net, &|| false, true).unwrap();
        assert_eq!(fs::read_to_string(root(&paths).join("calls")).unwrap(), "called\ncalled\n");
        assert_eq!(ensure_runtime(&paths, &net, &|| true, true).unwrap_err(), CANCELLED);
        assert!(net.requests().is_empty());
        for v in ["11.0.20261228-9", "11.0.20261228-10"] {
            fs::create_dir_all(base.join(v)).unwrap();
            fs::write(base.join(v).join("proton"), "").unwrap();
        }
        assert_eq!(runtime(&paths), Some(base.join("11.0.20261228-10")));
    }

    #[test]
    fn the_store_owns_the_runtime_and_profile_and_heronite_tracks_its_foreground_process() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = PlanContext::load(&DataPaths::at(dir.path().join("with spaces")));
        let bin = ferestre(&ctx.paths).get_program().to_string_lossy().into_owned();
        let state = root(&ctx.paths);
        let id = "9NKX70BBCDRN";
        let mut game = GameInfo { app_name: format!("xbox_pc_{id}"), runner: "sideload".into(), is_installed: true, ..Default::default() };
        game.install.install_path = Some("/games/one".into());
        let mut meta = LocalGameMeta {
            runner: game.runner.clone(),
            app_name: game.app_name.clone(),
            store_game_id: Some(format!("pc_{id}")),
            source: xbox::SOURCE.into(),
            launch_kind: xbox::LAUNCH_KIND.into(),
            ..Default::default()
        };
        meta.extra.insert(xbox::STORE_ID_KEY.into(), json!(id));
        let mut s = GameSettings {
            use_game_mode: true,
            steam_runtime: Some("sniper".into()),
            launcher_args: "--force".into(),
            env_options: vec![
                ("XODUS_CLI_DIR".into(), "/other".into()),
                ("XODUS_GAMES_DIR".into(), "/other".into()),
                ("TEST".into(), "ok".into()),
            ],
            ..Default::default()
        };
        s.sandbox.enabled = true;
        s.fps_limit.limit = 60;
        let plan = |probe: &FakeProbe, meta: &LocalGameMeta, s: &GameSettings| {
            build_plan_with_settings(&ctx, probe, &game, Some(meta), s, &Default::default())
        };
        // An existing account survives an upgrade to a new, not yet downloaded helper.
        let probe = FakeProbe::new("/h").with_path("/games/one").with_bin("gamemoderun", "/bin/gamemoderun");
        assert!(plan(&probe, &meta, &s).unavailable_reason().is_some());
        let probe = probe.with_path(&state.join("config/ferestre/account-roles.json").to_string_lossy());
        let LaunchPlan::Native(p) = plan(&probe, &meta, &s) else { panic!() };
        let cmd = launch_command(&ctx.paths, p.prep.ferestre.as_ref().unwrap(), &p.command);
        let argv: Vec<_> = std::iter::once(&cmd.program).chain(&cmd.args).map(String::as_str).collect();
        assert!(argv.ends_with(&["/bin/gamemoderun", &bin, "run", id]));
        assert_eq!(cmd.env["TEST"], "ok");
        assert_ne!(cmd.env["XODUS_CLI_DIR"], "/other");
        assert_eq!(cmd.env["XODUS_GAMES_DIR"], state.join("games").to_string_lossy());
        assert_eq!(cmd.env["XODUS_PROFILE_DIR"], state.join("profiles").to_string_lossy());
        assert_eq!(cmd.env["XODUS_REQUIRE_SIGNED_PACKAGE"], "1");
        assert!(!cmd.env.contains_key("PROTONPATH"));
        assert_eq!(cmd.env["VKD3D_FRAME_RATE"], "60");
        assert!(p.handoff.is_none() && p.prep.wine.is_none() && !p.prep.umu && p.stop.kill_patterns.is_empty());
        if crate::sandbox::supported() {
            s.sandbox_override = Some(true);
            assert!(plan(&probe, &meta, &s).unavailable_reason().is_some());
            s.sandbox_override = None;
        }
        meta.extra.insert(xbox::STORE_ID_KEY.into(), json!("--force"));
        assert!(plan(&probe, &meta, &s).unavailable_reason().is_some());
    }
}
