use super::*;
use crate::saves::SaveEnv;

fn game(locations: serde_json::Value) -> Game {
    serde_json::from_value(serde_json::json!({ "id": "g", "save_locations": locations })).unwrap()
}

fn ctx(install: &Path) -> SaveContext {
    SaveContext {
        platform: "linux".into(),
        install_dir: Some(install.to_path_buf()),
        env: SaveEnv::Native,
    }
}

/// A Windows build run through Proton, with its prefix under `root`.
fn proton(root: &Path) -> SaveContext {
    SaveContext {
        platform: "windows".into(),
        install_dir: Some(root.join("install")),
        env: SaveEnv::Prefix {
            root: root.to_path_buf(),
            user: "steamuser".into(),
        },
    }
}

/// A Windows build in a plain Wine prefix whose user is `user` (the same
/// layout as a Windows machine's `C:\Users\<user>`).
fn wine(prefix: &Path, user: &str) -> SaveContext {
    SaveContext {
        platform: "windows".into(),
        install_dir: Some(prefix.join("install")),
        env: SaveEnv::Wine {
            prefix: prefix.to_path_buf(),
            user: user.into(),
        },
    }
}

fn write(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn empty_fingerprint() -> String {
    hex::encode(Sha256::digest(b""))
}

#[test]
fn zips_and_restores_save_locations() {
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("games/x");
    fs::create_dir_all(install.join("Saves/sub")).unwrap();
    fs::create_dir_all(install.join("Config")).unwrap();
    fs::write(install.join("Saves/0.sav"), b"slot 0").unwrap();
    fs::write(install.join("Saves/settings.txt"), b"not a save").unwrap();
    fs::write(install.join("Saves/sub/1.sav"), b"nested").unwrap();
    fs::write(install.join("Config/opts.ini"), b"opts").unwrap();
    fs::write(install.join("profile.dat"), b"profile").unwrap();
    let g = game(serde_json::json!([
        { "platform": "linux", "path": "{game}/Saves/*.sav" },
        { "platform": "windows", "path": "{game}\\Other" },
        { "platform": "linux", "path": "{game}/Config" },
        { "platform": "linux", "path": "{game}/profile.dat" },
        { "platform": "linux", "path": "{game}" },
    ]));
    let ctx = ctx(&install);
    let locs = locations(&g, &ctx);
    assert_eq!(
        locs.iter().map(|l| l.index).collect::<Vec<_>>(),
        [0, 1, 2],
        "Windows entries don't count; the whole install folder is too broad"
    );

    let first = scan(&locs).unwrap();
    let names: Vec<&str> = first.files.iter().map(|f| f.zip_path.as_str()).collect();
    assert_eq!(
        names,
        [
            "locations/0/0.sav",
            "locations/1/opts.ini",
            "locations/2/profile.dat"
        ],
        "wildcards match one level and other files are left out"
    );
    let zip = build_zip("g", "linux", &locs, &first).unwrap();

    // Change and add saves, then restore the snapshot over them.
    fs::write(install.join("Saves/0.sav"), b"slot 0, later").unwrap();
    fs::write(install.join("Saves/2.sav"), b"new slot").unwrap();
    assert_ne!(scan(&locs).unwrap().fingerprint, first.fingerprint);
    restore(&zip, "linux", &locs).unwrap();
    assert_eq!(fs::read(install.join("Saves/0.sav")).unwrap(), b"slot 0");
    assert!(
        !install.join("Saves/2.sav").exists(),
        "files not in the snapshot go"
    );
    assert!(
        install.join("Saves/settings.txt").exists(),
        "unrelated files stay"
    );
    assert_eq!(scan(&locs).unwrap().fingerprint, first.fingerprint);

    assert!(
        restore(&zip, "windows", &locs).is_err(),
        "other platforms are refused"
    );
}

#[test]
fn restores_into_missing_folders_and_files() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("a/game");
    fs::create_dir_all(from.join("Config")).unwrap();
    fs::write(from.join("Config/opts.ini"), b"opts").unwrap();
    fs::write(from.join("profile.dat"), b"profile").unwrap();
    let g = game(serde_json::json!([
        { "platform": "linux", "path": "{game}/Config" },
        { "platform": "linux", "path": "{game}/profile.dat" },
    ]));
    let locs = locations(&g, &ctx(&from));
    let first = scan(&locs).unwrap();
    let zip = build_zip("g", "linux", &locs, &first).unwrap();

    // Another device where neither exists yet.
    let to = dir.path().join("b/game");
    let locs = locations(&g, &ctx(&to));
    restore(&zip, "linux", &locs).unwrap();
    assert_eq!(fs::read(to.join("Config/opts.ini")).unwrap(), b"opts");
    assert_eq!(fs::read(to.join("profile.dat")).unwrap(), b"profile");
    // Read back the same, whether the single file is known to be one yet.
    assert_eq!(scan(&locs).unwrap().fingerprint, first.fingerprint);
    let again = locations(&g, &ctx(&to));
    assert_eq!(scan(&again).unwrap().fingerprint, first.fingerprint);
    // And restoring again over it works.
    restore(&zip, "linux", &again).unwrap();
}

#[test]
fn refuses_archives_escaping_the_save_folder() {
    use zip::{write::SimpleFileOptions, ZipWriter};
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("games/x");
    let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/Saves" }]));
    let locs = locations(&g, &ctx(&install));
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default();
    zip.start_file(MANIFEST, opts).unwrap();
    zip.write_all(
        br#"{"format":1,"game_id":"g","platform":"linux","locations":[],"created_at":""}"#,
    )
    .unwrap();
    zip.start_file("locations/0/../../evil", opts).unwrap();
    zip.write_all(b"x").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    assert!(restore(&bytes, "linux", &locs).is_err());
    assert!(!dir.path().join("games/evil").exists());
}

#[test]
fn refuses_symlink_entries() {
    use zip::{write::SimpleFileOptions, ZipWriter};
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("games/x");
    let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/Saves" }]));
    let locs = locations(&g, &ctx(&install));
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default();
    zip.start_file(MANIFEST, opts).unwrap();
    zip.write_all(
        br#"{"format":1,"game_id":"g","platform":"linux","locations":[{"index":0,"path":"{game}/Saves"}],"created_at":""}"#,
    )
    .unwrap();
    zip.add_symlink("locations/0/link", "/etc/passwd", opts)
        .unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    assert!(restore(&bytes, "linux", &locs).is_err());
    assert!(!install.join("Saves/link").exists());
    assert!(fs::symlink_metadata(install.join("Saves/link")).is_err());
}

#[test]
fn spots_empty_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("games/x");
    fs::create_dir_all(install.join("Saves")).unwrap();
    let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/Saves" }]));
    let locs = locations(&g, &ctx(&install));
    let empty = scan(&locs).unwrap();
    assert_eq!(empty.fingerprint, empty_fingerprint());
    let zip = build_zip("g", "linux", &locs, &empty).unwrap();
    assert_eq!(read_archive(&zip).unwrap().save_files(), 0);
    // Only a log: still no saves.
    fs::write(install.join("Saves/Player.log"), b"log").unwrap();
    let only_log = scan(&locs).unwrap();
    assert_eq!(only_log.fingerprint, empty_fingerprint());
    assert_ne!(only_log.legacy_fingerprint, empty_fingerprint());
    fs::write(install.join("Saves/a"), b"a").unwrap();
    let some = scan(&locs).unwrap();
    let zip = build_zip("g", "linux", &locs, &some).unwrap();
    assert_eq!(read_archive(&zip).unwrap().save_files(), 1);
}

/// The layout of a Unity game's LocalLow folder: saves next to the player
/// log and analytics, which change on every launch.
#[test]
fn volatile_files_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("prefix");
    let game_dir = root.join("pfx/drive_c/users/steamuser/AppData/LocalLow/Studio/Some Game");
    write(&game_dir.join("Player.log"), b"run 1");
    write(&game_dir.join("Player-prev.log"), b"run 0");
    write(&game_dir.join("Unity/0a1b/Analytics/values"), b"a");
    write(&game_dir.join("save.dat"), b"progress");
    write(&game_dir.join("Crashes/c1/crash.dmp"), b"dump");
    let g = game(serde_json::json!([
        { "platform": "windows", "path": "{userprofile\\appdata\\locallow}\\Studio\\Some Game" },
    ]));
    let ctx = proton(&root);
    let locs = locations(&g, &ctx);
    let first = scan(&locs).unwrap();
    assert_eq!(
        first
            .files
            .iter()
            .map(|f| f.zip_path.as_str())
            .collect::<Vec<_>>(),
        ["locations/0/save.dat"]
    );

    // Launching again rewrites the logs and analytics: not a change.
    write(&game_dir.join("Player.log"), b"run 2, longer");
    write(&game_dir.join("Unity/0a1b/Analytics/values"), b"b");
    let second = scan(&locs).unwrap();
    assert_eq!(second.fingerprint, first.fingerprint);
    assert_ne!(
        second.legacy_fingerprint, first.legacy_fingerprint,
        "older records compare everything"
    );

    // Restoring leaves the logs alone and doesn't bring any.
    let zip = build_zip("g", "windows", &locs, &second).unwrap();
    write(&game_dir.join("save.dat"), b"other");
    restore(&zip, "windows", &locs).unwrap();
    assert_eq!(fs::read(game_dir.join("save.dat")).unwrap(), b"progress");
    assert_eq!(
        fs::read(game_dir.join("Player.log")).unwrap(),
        b"run 2, longer"
    );
}

/// Records written before volatile files were left out hold a fingerprint
/// over every file, computed like this.
#[test]
fn legacy_fingerprint_matches_older_versions() {
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("games/x");
    write(&install.join("Saves/b.sav"), b"b");
    write(&install.join("Saves/a.sav"), b"a");
    write(&install.join("Saves/output.log"), b"log");
    let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/Saves" }]));
    let locs = locations(&g, &ctx(&install));
    let mut old = Sha256::new();
    for (name, data) in [
        ("a.sav", &b"a"[..]),
        ("b.sav", &b"b"[..]),
        ("output.log", &b"log"[..]),
    ] {
        let hash = fsutil::sha256_hex(data);
        old.update(format!("locations/0/{name}\0{}\0{hash}\n", data.len()));
    }
    assert_eq!(
        scan(&locs).unwrap().legacy_fingerprint,
        hex::encode(old.finalize())
    );
}

const LOCALLOW_SAVES: &str = "{userprofile\\appdata\\locallow}\\Studio\\Some Game\\Saves.mod\\";

/// A Windows game run through Proton on one computer; its saves restored on
/// a new computer whose prefix doesn't exist yet, and on one whose prefix
/// user is someone else (plain Wine, or Windows itself).
#[test]
fn saves_move_between_prefixes_and_users() {
    let dir = tempfile::tempdir().unwrap();
    let g = game(serde_json::json!([
        { "platform": "windows", "path": LOCALLOW_SAVES },
        { "platform": "windows", "path": "{userprofile\\documents}\\My Games\\Some Game" },
        { "platform": "linux", "path": "{xdgdatahome}/Some Game" },
    ]));

    let a = dir.path().join("a");
    let a_home = a.join("pfx/drive_c/users/steamuser");
    write(
        &a_home.join("AppData/LocalLow/Studio/Some Game/Saves.mod/world1/data.bin"),
        b"world",
    );
    write(
        &a_home.join("AppData/LocalLow/Studio/Some Game/Saves.mod/index.json"),
        b"{}",
    );
    write(
        &a_home.join("Documents/My Games/Some Game/settings.ini"),
        b"ini",
    );
    let a_locs = locations(&g, &proton(&a));
    assert_eq!(a_locs.len(), 2, "only the Windows entries");
    let a_scan = scan(&a_locs).unwrap();
    assert_eq!(a_scan.files.len(), 3);
    let zip = build_zip("g", "windows", &a_locs, &a_scan).unwrap();

    // New computer: Ferric restores before the first launch creates the
    // prefix. The files go where Proton will look.
    let b = dir.path().join("b");
    let b_locs = locations(&g, &proton(&b));
    assert!(scan(&b_locs).unwrap().files.is_empty());
    restore(&zip, "windows", &b_locs).unwrap();
    let b_home = b.join("pfx/drive_c/users/steamuser");
    assert_eq!(
        fs::read(b_home.join("AppData/LocalLow/Studio/Some Game/Saves.mod/world1/data.bin"))
            .unwrap(),
        b"world"
    );
    assert_eq!(
        fs::read(b_home.join("Documents/My Games/Some Game/settings.ini")).unwrap(),
        b"ini"
    );
    let b_scan = scan(&b_locs).unwrap();
    assert_eq!(
        b_scan.fingerprint, a_scan.fingerprint,
        "the same saves have the same fingerprint on every computer"
    );
    assert_eq!(
        archive_fingerprint(&read_archive(&zip).unwrap(), &b_locs),
        b_scan.fingerprint,
        "and the archive's matches what it restores to"
    );

    // The game then creates its folders in another case: still the same
    // place, not a moved one.
    let b_before = bases(&b_locs);
    fs::rename(
        b_home.join("AppData/LocalLow/Studio"),
        b_home.join("AppData/LocalLow/STUDIO"),
    )
    .unwrap();
    let b_locs = locations(&g, &proton(&b));
    assert!(b_locs[0].resolved.to_string_lossy().contains("STUDIO"));
    assert!(decide::same_bases(&b_before, &bases(&b_locs)));
    assert_eq!(scan(&b_locs).unwrap().fingerprint, a_scan.fingerprint);

    // A Wine prefix (or a Windows machine) with a real user name.
    let c = dir.path().join("c");
    let c_locs = locations(&g, &wine(&c, "alice"));
    restore(&zip, "windows", &c_locs).unwrap();
    assert_eq!(
        fs::read(c.join(
            "drive_c/users/alice/AppData/LocalLow/Studio/Some Game/Saves.mod/world1/data.bin"
        ))
        .unwrap(),
        b"world"
    );
    assert_eq!(scan(&c_locs).unwrap().fingerprint, a_scan.fingerprint);
    assert!(
        !decide::same_bases(&bases(&a_locs), &bases(&c_locs)),
        "another prefix counts as moved"
    );
}

#[test]
fn matches_locations_by_template_when_the_list_changed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("p");
    let home = root.join("pfx/drive_c/users/steamuser");
    write(&home.join("Documents/My Games/X/opts.ini"), b"opts");
    write(&home.join("AppData/LocalLow/Studio/X/save.dat"), b"save");
    let before = game(serde_json::json!([
        { "platform": "windows", "path": "{userprofile\\documents}\\My Games\\X" },
        { "platform": "windows", "path": "{userprofile\\appdata\\locallow}\\Studio\\X" },
    ]));
    let locs = locations(&before, &proton(&root));
    let zip = build_zip("g", "windows", &locs, &scan(&locs).unwrap()).unwrap();

    // The server's list was reordered and grew; a trailing separator and
    // the case changed too.
    let after = game(serde_json::json!([
        { "platform": "windows", "path": "{appdata}\\X" },
        { "platform": "windows", "path": "{USERPROFILE\\AppData\\LocalLow}\\Studio\\X\\" },
        { "platform": "windows", "path": "{userprofile\\documents}\\My Games\\X" },
    ]));
    let other = dir.path().join("q");
    let locs = locations(&after, &proton(&other));
    restore(&zip, "windows", &locs).unwrap();
    let home = other.join("pfx/drive_c/users/steamuser");
    assert_eq!(
        fs::read(home.join("Documents/My Games/X/opts.ini")).unwrap(),
        b"opts"
    );
    assert_eq!(
        fs::read(home.join("AppData/LocalLow/Studio/X/save.dat")).unwrap(),
        b"save"
    );
    assert!(!home.join("AppData/Roaming/X").exists());
}

#[test]
fn falls_back_to_the_position_for_a_renamed_template() {
    let manifest = vec![ManifestLocation {
        index: 0,
        path: "{game}/Saves".into(),
    }];
    let dir = tempfile::tempdir().unwrap();
    let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/SaveData" }]));
    let locs = locations(&g, &ctx(dir.path()));
    assert_eq!(map_locations(&manifest, &locs), [(0, 0)]);
    let none: Vec<Location> = Vec::new();
    assert!(map_locations(&manifest, &none).is_empty());
}

#[test]
fn refuses_files_with_no_place_here() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("a");
    write(&from.join("A/a"), b"a");
    write(&from.join("B/b"), b"b");
    let two = game(serde_json::json!([
        { "platform": "linux", "path": "{game}/A" },
        { "platform": "linux", "path": "{game}/B" },
    ]));
    let locs = locations(&two, &ctx(&from));
    let zip = build_zip("g", "linux", &locs, &scan(&locs).unwrap()).unwrap();

    let to = dir.path().join("b");
    write(&to.join("A/mine"), b"mine");
    let one = game(serde_json::json!([{ "platform": "linux", "path": "{game}/A" }]));
    let locs = locations(&one, &ctx(&to));
    assert!(
        restore(&zip, "linux", &locs).is_err(),
        "a partial restore would later upload without the other folder"
    );
    assert_eq!(
        fs::read(to.join("A/mine")).unwrap(),
        b"mine",
        "nothing changed"
    );
    assert!(!to.join("A/a").exists());
}

#[test]
fn a_failed_restore_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("a");
    write(&from.join("S/keep.sav"), b"new");
    write(&from.join("S/sub/deep.sav"), b"deep");
    let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/S" }]));
    let locs = locations(&g, &ctx(&from));
    let zip = build_zip("g", "linux", &locs, &scan(&locs).unwrap()).unwrap();

    let to = dir.path().join("b");
    write(&to.join("S/keep.sav"), b"old");
    // `sub` is a file here, so `sub/deep.sav` can't be written.
    write(&to.join("S/sub"), b"in the way");
    let locs = locations(&g, &ctx(&to));
    let before = scan(&locs).unwrap();
    assert!(restore(&zip, "linux", &locs).is_err());
    assert_eq!(fs::read(to.join("S/keep.sav")).unwrap(), b"old");
    assert_eq!(scan(&locs).unwrap().fingerprint, before.fingerprint);
    let leftovers: Vec<_> = fs::read_dir(to.join("S"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(TMP_SUFFIX))
        .collect();
    assert!(leftovers.is_empty(), "staged files are cleaned up");
}

#[test]
fn ignores_and_cleans_staged_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("x");
    write(&install.join("S/a.sav"), b"a");
    let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/S" }]));
    let locs = locations(&g, &ctx(&install));
    let clean = scan(&locs).unwrap();
    let zip = build_zip("g", "linux", &locs, &clean).unwrap();
    // A crash midway through an earlier restore.
    let stray = install.join(format!("S/.b.sav{TMP_SUFFIX}"));
    write(&stray, b"half");
    assert_eq!(scan(&locs).unwrap().fingerprint, clean.fingerprint);
    restore(&zip, "linux", &locs).unwrap();
    assert!(!stray.exists());
}

#[test]
fn local_files_that_match_the_cloud_need_no_question() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    write(&a.join("S/a.sav"), b"same");
    let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/S" }]));
    let locs = locations(&g, &ctx(&a));
    let zip = build_zip("g", "linux", &locs, &scan(&locs).unwrap()).unwrap();
    // Copied over by hand to another computer that never synced.
    let b = dir.path().join("b");
    write(&b.join("S/a.sav"), b"same");
    let b_locs = locations(&g, &ctx(&b));
    let archive = read_archive(&zip).unwrap();
    assert_eq!(
        archive_fingerprint(&archive, &b_locs),
        scan(&b_locs).unwrap().fingerprint
    );
    write(&b.join("S/a.sav"), b"different");
    assert_ne!(
        archive_fingerprint(&archive, &b_locs),
        scan(&b_locs).unwrap().fingerprint
    );
}

#[test]
fn manifest_describes_the_files() {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("S/a.sav"), b"abc");
    let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/S" }]));
    let locs = locations(&g, &ctx(dir.path()));
    let zip = build_zip("g", "linux", &locs, &scan(&locs).unwrap()).unwrap();
    let m = read_archive(&zip).unwrap().manifest;
    assert_eq!(m.files, Some(1));
    assert_eq!(m.bytes, Some(3));
    assert!(m.newest_modified_at.is_some());
    assert_eq!(m.locations[0].path, "{game}/S");
}

#[test]
fn volatile_names() {
    for v in [
        "Player.log",
        "logs/output_log.txt",
        "Crashes/x/report.json",
        "Unity/abc/Analytics/values",
        "x.dmp",
    ] {
        assert!(is_volatile(v), "{v}");
    }
    for s in [
        "save.dat",
        "Saves.mod/world1/data.bin",
        "logbook.sav",
        "Unity/settings.json",
        "analytics.sav",
    ] {
        assert!(!is_volatile(s), "{s}");
    }
}
