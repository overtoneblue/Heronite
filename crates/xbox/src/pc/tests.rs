use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use heronite_data::proc::Cancel;
use heronite_data::store_libraries::Source;
use heronite_data::Library;
use heronite_launch::xbox::pc::ferestre;

use super::*;
use crate::collection::{self, Report};
use crate::XboxGame;

const ID: &str = "9NKX70BBCDRN";
const APP: &str = "xbox_pc_9nkx70bbcdrn";
const KEY: &str = "sideload_xbox_pc_9nkx70bbcdrn";

fn game() -> Product {
    Product { id: ID.into(), name: "A game".into(), bytes: Some(8192), cover: Some("https://example.org/game.jpg".into()) }
}

fn executable(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn a_game_pass_choice_is_remembered_separately_from_windows_and_the_account() {
    let temp = tempfile::tempdir().unwrap();
    let paths = DataPaths::at(temp.path());
    let win = XboxGame {
        family: "Title_pkg".into(),
        title: "Windows".into(),
        app_id: "App".into(),
        folder: "/windows/game".into(),
        ..Default::default()
    };
    collection::sync(&paths, &[win]).unwrap();
    Source::Xbox.set_enabled(&paths, false).unwrap();
    assert_eq!(add(&paths, game()).unwrap().0, Report::default());
    assert!(Library::load(&paths).unwrap().get(KEY).is_none());
    Source::Xbox.set_enabled(&paths, true).unwrap();
    assert_eq!(add(&paths, game()).unwrap().0.added, 1);
    assert_eq!(sync(&paths, false).unwrap().0, Report::default());
    let lib = Library::load(&paths).unwrap();
    assert!(lib.get("sideload_xbox_title_pkg").unwrap().installed);
    let g = lib.get(KEY).unwrap();
    assert!(!g.installed && g.is_xbox());
    let meta = g.meta.as_deref().unwrap();
    assert_eq!(download_bytes(meta), Some(8192));
    assert!(meta.launcher_args.is_none());
    assert_eq!(g.game.art_square.as_deref(), game().cover.as_deref());
    assert!(add(&paths, Product { id: "../malformed".into(), ..game() }).is_err());
    assert!(!root(&paths).exists(), "no account or helper needed to browse");
    collection::mark_removed(&paths, APP).unwrap();
    collection::sync(&paths, &[]).unwrap();
    assert!(heronite_data::xbox::XboxPrefs::load(&paths).removed.contains(APP));
    add(&paths, game()).unwrap();
    assert!(!heronite_data::xbox::XboxPrefs::load(&paths).removed.contains(APP));
    collection::mark_removed(&paths, APP).unwrap();
    Source::Xbox.set_enabled(&paths, false).unwrap();
    restore(&paths, game()).unwrap();
    assert!(!heronite_data::xbox::XboxPrefs::load(&paths).removed.contains(APP));
    assert!(!Source::Xbox.enabled(&paths));
    assert!(Library::load(&paths).unwrap().get(KEY).is_some());
    Source::Xbox.set_enabled(&paths, true).unwrap();

    // A corrupted install cannot be acted on, or block unrelated imports.
    let pending = library::pending(&paths, ID);
    fs::create_dir_all(pending.parent().unwrap()).unwrap();
    fs::write(pending, "{").unwrap();
    assert!(library::record(&paths, ID).is_err());
    assert_eq!(add(&paths, Product { id: "9NBLGGH2JHXJ".into(), name: "Another game".into(), ..game() }).unwrap().0.added, 1);
}

#[test]
fn a_finished_download_needs_a_record_and_an_empty_mount_is_not_the_game() {
    use heronite_data::install_health::{check_game_presence, MountCache, MountPoint, Mounts};

    let temp = tempfile::tempdir().unwrap();
    let paths = DataPaths::at(temp.path().join("data"));
    let drive = temp.path().join("Games HDD");
    let dir = drive.join("game");
    fs::create_dir_all(&dir).unwrap();
    add(&paths, game()).unwrap();

    // The client published the container, but Ferestre has not recorded it yet.
    let pending = library::pending(&paths, ID);
    json_store::write(&pending, &json!({"product_id":ID, "dir":dir, "library":drive, "reservation":42})).unwrap();
    fs::write(library::marker(&dir, 42), "").unwrap();
    fs::write(dir.join(".xodus-streaming.msixvc"), "data").unwrap();
    sync(&paths, false).unwrap();
    assert_eq!(Library::load(&paths).unwrap().get(KEY).unwrap().xbox_transfer(), Some("resume"));

    fs::remove_file(pending).unwrap();
    json_store::write(&library::installed(&paths, ID), &json!({"product_id":ID, "dir":dir})).unwrap();
    let mounted = Mounts::from_entries(vec![MountPoint { point: drive.clone(), fs: "ext4".into(), source: "portable".into() }]);
    let mut cache = MountCache::default();
    cache.observe(KEY, &dir, &mounted);
    cache.save(&paths);
    fs::rename(&dir, drive.join("away")).unwrap();
    fs::create_dir(&dir).unwrap();
    sync(&paths, false).unwrap();
    let lib = Library::load(&paths).unwrap();
    let installed = lib.get(KEY).unwrap();
    assert!(installed.installed);
    assert!(check_game_presence(&paths, installed, "", &Mounts::current(), &mut cache).is_storage_unavailable());
    assert_eq!(Path::new(&cache.get(KEY).unwrap().mount_point), drive);
}

#[test]
fn client_contract_preserves_credentials_resume_and_the_install_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let paths = DataPaths::at(temp.path().join("Test PC"));
    let state = root(&paths);
    let cli = PathBuf::from(client(&paths).get_program());
    executable(&cli.with_file_name("xodus-service"), "exit 1");
    executable(&cli.parent().unwrap().parent().unwrap().join("scripts/proton-wine-shim.sh"), "exit 1");
    executable(
        &cli,
        r#"
id=0123456789abcdef0123456789abcdef
if [ -f missing-libs ]; then exit 127; fi
if [ "$1" = add-account ]; then
    mkdir -p "$XODUS_PROFILE_DIR"
    label=Player
    if [ -f no-tag ]; then label=""; fi
    printf '{"label":"%s","id":"%s"}' "$label" "$id" > "$XODUS_PROFILE_DIR/$id.json"
    echo 'opening sign-in'
    printf '{"profile":{"id":"%s","label":"%s"}}\n' "$id" "$label"
else
    test "$*" = "--profile $id logout"
fi"#,
    );
    executable(
        Path::new(ferestre(&paths).get_program()),
        r#"
root="$XDG_STATE_HOME/ferestre"
record="$root/installed/9NKX70BBCDRN.json"
case "$1" in
  library)
    test "$2" = --json
    printf '{\n"source":"collections","schema":1,\n"titles":[]\n}\n' ;;
  install-runtime)
    mkdir -p "$root/runtimes/11.0.20261223.1"
    touch "$root/runtimes/11.0.20261223.1/proton"
    echo checked >> runtime-checks ;;
  install)
    test "$2" = 9NKX70BBCDRN
    dir="$3/my game"
    if [ -f "$record" ] && [ -f installed-dir ] && [ -d "$(cat installed-dir)" ]; then dir="$3"; fi
    if [ "${4:-}" = --json ]; then
        if [ -f wrong-plan ]; then dir="$3/../sibling"; fi
        printf '{"schema":1,"product_id":"%s","destination":"%s","content":["9N9RNPBLR7X3","9P84QCTDHD04","9NN6VS9SPW2R"]}' "$2" "$dir"
        exit 0
    fi
    test "$XODUS_REQUIRE_SIGNED_PACKAGE" = 1 && test "$FERESTRE_GUI_CANCELLATION" = 1
    test -f "$root/runtimes/11.0.20261223.1/proton"
    test -d "$dir"
    if [ -f occupied ]; then
        echo keep > "$dir/unrelated"
        exit 1
    fi
    echo ":: $2 -> $dir" >&2
    if [ -f deny ]; then
        touch "$dir/.ferestre-streaming.lock"
        echo 'private-login-output' >&2
        echo 'FERESTRE_TRANSFER_DIAGNOSTIC_V1 license 0' >&2
        exit 1
    fi
    if [ -f offline ]; then
        echo part > "$dir/.xodus-streaming-tmp.msixvc"
        exit 1
    fi
    if [ -f early ]; then
        touch "$dir/.ferestre-streaming.lock" "$dir/incomplete"
        exit 1
    fi
    if [ -f "$record" ]; then
        rm "$dir/.ferestre-update-incomplete-v1"
    elif [ ! -f base-only ]; then
        grep -q part "$dir/.xodus-streaming-tmp.msixvc"
        rm "$dir/.xodus-streaming-tmp.msixvc"
    fi
    mkdir -p "$root/installed"
    touch "$dir/.xodus-streaming.msixvc"
    printf '%s' "$dir" > installed-dir
    printf '{"product_id":"%s","dir":"%s","package_version":"1"}' "$2" "$dir" > "$record"
    if [ -f base-only ]; then exit 1; fi
    addon="$XODUS_GAMES_DIR/9n9rnpblr7x3"
    mkdir -p "$addon"
    touch "$addon/.xodus-streaming.msixvc"
    printf '{"product_id":"9N9RNPBLR7X3","dir":"%s"}' "$addon" > "$root/installed/9N9RNPBLR7X3.json"
    echo 'FERESTRE_PROGRESS {"schema":1,"completedBytes":8192,"totalBytes":8192,"networkBytes":1024}' >&2 ;;
  uninstall)
    dir="$XODUS_GAMES_DIR/my game"
    known=false
    if [ -f "$record" ]; then dir="$(cat installed-dir)"; known=true; fi
    if [ "$2" != 9NKX70BBCDRN ]; then
        record="$root/installed/$2.json"
        dir="$XODUS_GAMES_DIR/$(echo "$2" | tr A-Z a-z)"
        known=false
        if [ -f "$record" ]; then known=true; fi
    fi
    if [ "$3" = --json ]; then
        if [ -f wrong-plan ]; then dir="$XODUS_GAMES_DIR"; fi
        printf '{"schema":1,"product_id":"%s","directory":"%s","had_record":%s,"removing_files":true,"removing_prefix":false}' "$2" "$dir" "$known"
        exit 0
    fi
    test "$3" = --yes
    test "$#" = 3
    rm -f "$dir/.ferestre-streaming.lock" "$dir"/.heronite-xbox-*
    rm -f "$record" "$dir/.xodus-streaming.msixvc" "$dir/.xodus-streaming-tmp.msixvc" "$dir/.ferestre-update-incomplete-v1" "$dir/incomplete"
    rmdir "$dir" ;;
  *) exit 1 ;;
esac"#,
    );
    let folder = temp.path().join("Library With Spaces");
    let cancel = Cancel::default();
    add(&paths, game()).unwrap();
    assert!(install(&paths, APP, &folder, &cancel, &mut |_, _, _| {}).is_err());
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("missing-libs"), "").unwrap();
    assert!(sign_in(&paths).unwrap_err().to_string().contains("WebKitGTK"));
    fs::remove_file(state.join("missing-libs")).unwrap();
    let preferences = roles(&paths).with_file_name("presence.json");
    json_store::write(&preferences, &json!({"schema":1, "players":{"previous":{"share_games": false}}})).unwrap();
    assert_eq!(sign_in(&paths).unwrap(), "Player");
    let first = json_store::read_value(&roles(&paths)).unwrap()["generation"].clone();
    let prefs = json_store::read_value(&preferences).unwrap();
    assert_eq!(prefs["players"][profile(&paths).unwrap()]["share_games"], false);
    assert_eq!(prefs["players"]["previous"]["share_games"], false);
    assert_eq!(gamertag(&paths).as_deref(), Some("Player"));
    assert!(sync(&paths, true).unwrap().1.is_empty());
    assert!(install(&paths, APP, Path::new("../relative"), &cancel, &mut |_, _, _| {}).is_err());
    fs::write(state.join("deny"), "").unwrap();
    let err = install(&paths, APP, &folder, &cancel, &mut |_, _, _| {}).unwrap_err();
    assert!(!format!("{err:#}").contains("private-login-output"));
    assert!(!Library::load(&paths).unwrap().get(KEY).unwrap().installed);
    fs::remove_file(state.join("deny")).unwrap();
    let dest = folder.join("my game");
    assert!(!dest.exists());
    assert!(!folder.join(".heronite-9nkx70bbcdrn").exists());
    assert!(!state.join("content/9NKX70BBCDRN.json").exists());
    fs::write(state.join("wrong-plan"), "").unwrap();
    assert!(install(&paths, APP, &folder, &cancel, &mut |_, _, _| {}).is_err());
    assert!(!temp.path().join("sibling").exists());
    fs::remove_file(state.join("wrong-plan")).unwrap();

    // Something else populated the destination after planning. The
    // client refused it before starting, so no cleanup can touch it.
    fs::write(state.join("occupied"), "").unwrap();
    assert!(install(&paths, APP, &folder, &cancel, &mut |_, _, _| {}).is_err());
    assert!(uninstall(&paths, APP).is_err());
    assert!(dest.join("unrelated").is_file());
    fs::rename(&dest, folder.join("occupied")).unwrap();
    fs::remove_file(state.join("occupied")).unwrap();

    // A failure before the first resume marker can still be cleaned up.
    // Another directory moved into its place must never be deleted.
    fs::write(state.join("early"), "").unwrap();
    assert!(install(&paths, APP, &folder, &cancel, &mut |_, _, _| {}).is_err());
    assert!(dest.join(".ferestre-streaming.lock").is_file());
    assert_eq!(Library::load(&paths).unwrap().get(KEY).unwrap().xbox_transfer(), Some("cleanup"));
    fs::rename(&dest, folder.join("original")).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("incomplete"), "unrelated").unwrap();
    assert!(uninstall(&paths, APP).is_err());
    fs::write(dest.join(".xodus-streaming-tmp.msixvc"), "another game").unwrap();
    assert!(uninstall(&paths, APP).is_err());
    assert_eq!(fs::read_to_string(dest.join(".xodus-streaming-tmp.msixvc")).unwrap(), "another game");
    fs::rename(&dest, folder.join("other")).unwrap();
    fs::rename(folder.join("original"), &dest).unwrap();
    uninstall(&paths, APP).unwrap();
    assert!(folder.join("other/incomplete").is_file());
    fs::remove_file(state.join("early")).unwrap();

    // A network failure during the first install must keep the downloaded
    // bytes. Only a matching removal plan may delete the game's own folder.
    let record = library::installed(&paths, ID);
    json_store::write(&record, &json!({"product_id":ID, "dir":temp.path().join("old/game")})).unwrap();
    fs::write(state.join("offline"), "").unwrap();
    assert!(install(&paths, APP, &folder, &cancel, &mut |_, _, _| {}).is_err());
    assert!(!record.exists());
    let lib = Library::load(&paths).unwrap();
    let partial = lib.get(KEY).unwrap();
    assert!(!partial.installed);
    assert_eq!(partial.xbox_transfer(), Some("resume"));
    assert!(forget(&paths, APP).is_err());
    assert_eq!(partial.game.install.install_path.as_deref(), dest.to_str());
    let mounts = heronite_data::install_health::Mounts::current();
    if let Some(mount) = mounts.mount_of(&dest) {
        let cache = heronite_data::install_health::MountCache::load(&paths);
        assert_eq!(Path::new(&cache.get(KEY).unwrap().mount_point), mount.point);
    }
    // A remounted drive can assign the same files new inode and device
    // numbers. Recreate the tree, preserving only its contents.
    fs::rename(&dest, folder.join("previous")).unwrap();
    fs::create_dir(&dest).unwrap();
    for file in fs::read_dir(folder.join("previous")).unwrap().flatten() {
        fs::copy(file.path(), dest.join(file.file_name())).unwrap();
    }
    Source::Xbox.set_enabled(&paths, false).unwrap();
    json_store::update_value(&paths.sideload_library(), |doc| {
        assert_eq!(doc["games"][0]["app_name"], APP);
        doc["games"][0]["xboxTransfer"] = json!("offline");
        Ok(())
    })
    .unwrap();
    sync(&paths, false).unwrap();
    assert_eq!(Library::load(&paths).unwrap().get(KEY).unwrap().xbox_transfer(), Some("resume"));
    assert!(!Source::Xbox.enabled(&paths));
    Source::Xbox.set_enabled(&paths, true).unwrap();
    fs::write(state.join("wrong-plan"), "").unwrap();
    assert!(uninstall(&paths, APP).is_err());
    assert!(dest.join(".xodus-streaming-tmp.msixvc").is_file());
    fs::remove_file(state.join("wrong-plan")).unwrap();
    uninstall(&paths, APP).unwrap();
    assert!(!dest.exists());

    // Installation failed between registering the game and starting the
    // first companion. Play can later finish it on the private drive.
    fs::remove_file(state.join("offline")).unwrap();
    fs::write(state.join("base-only"), "").unwrap();
    assert!(install(&paths, APP, &folder, &cancel, &mut |_, _, _| {}).is_err());
    assert!(Library::load(&paths).unwrap().get(KEY).unwrap().installed);
    let private = state.join("games/9n9rnpblr7x3");
    let file = library::installed(&paths, "9N9RNPBLR7X3");
    fs::create_dir_all(&private).unwrap();
    fs::write(private.join(".xodus-streaming.msixvc"), "content").unwrap();
    json_store::write(&file, &json!({"product_id": "9N9RNPBLR7X3", "dir": private})).unwrap();
    uninstall(&paths, APP).unwrap();
    assert!(!private.exists() && !file.exists() && !dest.exists());
    fs::remove_file(state.join("base-only")).unwrap();

    fs::write(state.join("offline"), "").unwrap();
    assert!(install(&paths, APP, &folder, &cancel, &mut |_, _, _| {}).is_err());
    fs::remove_file(state.join("offline")).unwrap();
    let mut last = None;
    install(&paths, APP, &dest, &cancel, &mut |n, t, b| last = Some((n, t, b))).unwrap();
    assert_eq!(last, Some((8192, 8192, 1024)));
    let lib = Library::load(&paths).unwrap();
    let installed = lib.get(KEY).unwrap();
    assert!(installed.installed);
    assert!(!installed.game.rest.contains_key("xboxTransfer"));
    let content = folder.join(".heronite-9nkx70bbcdrn");
    let addon = content.join("9n9rnpblr7x3");
    assert!(addon.join(".xodus-streaming.msixvc").exists());
    fs::write(content.join("save"), "keep").unwrap();
    // The next companion was cancelled before its first block.
    let empty = content.join("9p84qctdhd04");
    fs::create_dir(&empty).unwrap();
    let locked = content.join("9nn6vs9spw2r");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join(".ferestre-streaming.lock"), "").unwrap();
    assert!(forget(&paths, APP).is_err());
    assert_eq!(installed.game.install.install_path.as_deref(), dest.to_str());
    fs::write(dest.join(".ferestre-update-incomplete-v1"), "").unwrap();
    assert!(sync(&paths, false).unwrap().1.is_empty());
    assert_eq!(fs::read_to_string(state.join("runtime-checks")).unwrap().lines().count(), 1);
    install(&paths, APP, &folder, &cancel, &mut |_, _, _| {}).unwrap();
    assert!(Library::load(&paths).unwrap().get(KEY).unwrap().installed);
    assert_eq!(fs::read_to_string(state.join("runtime-checks")).unwrap().lines().count(), 2);
    // Play finished a private copy, leaving a partial on the game drive.
    fs::rename(&addon, &private).unwrap();
    fs::create_dir(&addon).unwrap();
    fs::write(addon.join(".xodus-streaming-tmp.msixvc"), "part").unwrap();
    json_store::write(&file, &json!({"product_id": "9N9RNPBLR7X3", "dir": private})).unwrap();
    sign_out(&paths).unwrap();
    assert!(!signed_in(&paths));
    uninstall(&paths, APP).unwrap();
    assert!(!addon.exists() && !private.exists() && !empty.exists() && !locked.exists());
    assert!(content.join("save").is_file());
    assert!(!Library::load(&paths).unwrap().get(KEY).unwrap().installed);
    // A lost disk must not block reinstalls forever, even after logout.
    let missing = "/run/media/heronite-test/disconnected-xbox/games/test";
    json_store::write(&record, &json!({"product_id": ID, "dir": missing})).unwrap();
    sync(&paths, false).unwrap();
    assert!(Library::load(&paths).unwrap().get(KEY).unwrap().installed);
    forget(&paths, APP).unwrap();
    assert!(!record.exists());
    assert!(!Library::load(&paths).unwrap().get(KEY).unwrap().installed);
    let pending = library::pending(&paths, ID);
    json_store::write(&pending, &json!({"product_id": ID, "dir": missing, "library": "/run/media/heronite-test/disconnected-xbox"}))
        .unwrap();
    sync(&paths, false).unwrap();
    assert_eq!(Library::load(&paths).unwrap().get(KEY).unwrap().xbox_transfer(), Some("offline"));
    forget(&paths, APP).unwrap();
    assert!(!pending.exists());
    let old = temp.path().join("old-game");
    fs::create_dir(&old).unwrap();
    fs::write(old.join("notes"), "keep").unwrap();
    json_store::write(&record, &json!({"product_id": ID, "dir": old})).unwrap();
    forget(&paths, APP).unwrap();
    assert!(old.join("notes").is_file());
    fs::write(state.join("no-tag"), "").unwrap();
    assert_eq!(sign_in(&paths).unwrap(), "");
    assert_eq!(gamertag(&paths).as_deref(), Some(""));
    assert_ne!(json_store::read_value(&roles(&paths)).unwrap()["generation"], first);
    sign_out(&paths).unwrap();
    assert!(!signed_in(&paths));
}
