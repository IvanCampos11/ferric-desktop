use super::redact::{scrub_secrets, Redactor};
use super::store::{self, Status, Store};
use super::*;

/// What umu-run prints when the system's Python modules and libraries
/// don't match (seen after a partial update).
const UMU_LOG: &str = "\
Traceback (most recent call last):
  File \"/usr/bin/umu-run\", line 33, in <module>
    sys.exit(load_entry_point('umu-launcher', 'console_scripts', 'umu-run')())
  File \"/usr/lib/python3.13/site-packages/umu/__main__.py\", line 5, in <module>
    from umu.umu_run import main as umu_run
  File \"/usr/lib/python3.13/compression/zstd/__init__.py\", line 28, in <module>
    import _zstd
ImportError: /usr/lib/python3.13/lib-dynload/_zstd.cpython-313-x86_64-linux-gnu.so: undefined symbol: ZSTD_defaultCLevel
";

fn redactor() -> Redactor {
    Redactor::new(
        Some("/home/sam".into()),
        Some("sam".into()),
        Some("sams-tower".into()),
    )
}

#[test]
fn redacts_home_user_host_and_secrets() {
    let r = redactor();
    assert_eq!(
        r.apply("save at /home/sam/.local/share/x and /home/samuel/y"),
        "save at ~/.local/share/x and /home/samuel/y"
    );
    assert_eq!(
        r.apply("Z:\\home\\sam\\Games user=sam on sams-tower; samba ok"),
        "Z:\\home\\<user>\\Games user=<user> on <host>; samba ok"
    );
    assert_eq!(r.apply("/var/home/sam/Games"), "~/Games");
    assert_eq!(
        r.apply("GET https://sam:pw@example.com/x?token=abc&y=1"),
        "GET https://<redacted>@example.com/x?token=<redacted>&y=1"
    );
    assert_eq!(
        scrub_secrets("Authorization: Bearer abc.def"),
        "Authorization: <redacted>"
    );
    let token = "0123456789abcdef".repeat(4);
    assert_eq!(scrub_secrets(&format!("t={token}")), "t=<redacted>");
    // Ordinary log lines are left alone.
    let line = "err:module:import_dll Library vulkan-1.dll not found; keyboard ok";
    assert_eq!(scrub_secrets(line), line);
}

#[test]
fn host_name_is_kept_when_it_is_the_device_name() {
    let r = Redactor::new(None, None, Some("ab".into()));
    // Too short to replace safely.
    assert_eq!(r.apply("ab abc"), "ab abc");
    let r = Redactor::new(None, Some("me".into()), None);
    assert_eq!(r.apply("me and me"), "me and me");
}

#[test]
fn hints_name_the_known_causes() {
    let id = |text: &str| hints::find(text).map(|h| h.id);
    assert_eq!(id(UMU_LOG), Some("umu-python-mismatch"));
    assert_eq!(
        id("err: VK_ERROR_INCOMPATIBLE_DRIVER\n"),
        Some("missing-vulkan")
    );
    assert_eq!(
        id("This is a Windows game, and no way to run it was found. Install umu-launcher..."),
        Some("missing-runner")
    );
    assert_eq!(
        id("./game: error while loading shared libraries: libSDL2-2.0.so.0: cannot open shared object file"),
        Some("missing-library")
    );
    assert_eq!(
        id("Couldn't start the game: Permission denied (os error 13)"),
        Some("permission-denied")
    );
    assert_eq!(
        id("write failed: No space left on device"),
        Some("out-of-disk")
    );
    assert_eq!(
        id("./game: symbol lookup error: ./game: undefined symbol: SDL_Foo"),
        Some("library-mismatch")
    );
    assert_eq!(id("Loading level 1\nGoodbye\n"), None);
}

#[test]
fn error_line_skips_traceback_frames() {
    assert_eq!(
        hints::error_line(UMU_LOG).unwrap(),
        "ImportError: /usr/lib/python3.13/lib-dynload/_zstd.cpython-313-x86_64-linux-gnu.so: undefined symbol: ZSTD_defaultCLevel"
    );
    assert_eq!(hints::error_line("all good\nbye\n"), None);
    assert_eq!(
        hints::error_line("x\nSegmentation fault (core dumped)\nbye\n").unwrap(),
        "Segmentation fault (core dumped)"
    );
}

#[test]
fn builds_a_redacted_report_for_the_umu_case() {
    let mut problem = Problem::new(Kind::GameExit).game("game_1", Some("ver_1"));
    problem.exit_code = Some(1);
    problem.runtime_seconds = Some(0.83);
    problem.runner = Some(("umu".into(), Some("GE-Proton9-20".into())));
    let log = UMU_LOG.replace("/usr/bin", "/home/sam/.local/bin");
    let facts = Facts {
        os: Some("Arch Linux".into()),
        kernel: Some("6.12.4-arch1-1".into()),
        app_version: Some("0.9.0".into()),
    };
    let report = build(
        &problem,
        &facts,
        Some(&log),
        Some("[WARN] sam's thing"),
        &redactor(),
    );
    assert_eq!(report.kind, Kind::GameExit);
    assert_eq!(report.hint.as_deref(), Some("umu-python-mismatch"));
    assert!(report
        .summary
        .as_deref()
        .unwrap()
        .starts_with("Your system's umu-launcher and Python packages are out of sync"));
    assert!(report
        .error_line
        .as_deref()
        .unwrap()
        .contains("ZSTD_defaultCLevel"));
    assert_eq!(report.runtime_seconds, Some(0.8));
    assert_eq!(report.runner_version.as_deref(), Some("GE-Proton9-20"));
    let game_log = report.game_log.as_deref().unwrap();
    assert!(game_log.contains("~/.local/bin/umu-run"), "{game_log}");
    assert!(!game_log.contains("/home/sam"));
    assert_eq!(report.app_log.as_deref(), Some("[WARN] <user>'s thing"));
    // On the wire: snake_case kind, all fields the server knows.
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["kind"], "game_exit");
    assert_eq!(json["count"], 1);
    assert!(json["occurred_at"].as_str().unwrap().ends_with('Z'));

    // Without a hint, Ferric's message is the summary.
    let plain = build(
        &Problem::new(Kind::InstallFailed).message("The game files changed on the server."),
        &facts,
        None,
        None,
        &redactor(),
    );
    assert_eq!(plain.hint, None);
    assert_eq!(
        plain.summary.as_deref(),
        Some("The game files changed on the server.")
    );
    assert_eq!(plain.error_line, plain.summary);
    assert_eq!(plain.game_log, None);
}

fn report(kind: Kind, game: &str, line: &str) -> Report {
    let mut problem = Problem::new(kind).game(game, None);
    problem.message = Some(line.into());
    build(
        &problem,
        &Facts::default(),
        None,
        None,
        &Redactor::default(),
    )
}

#[test]
fn repeats_are_joined_and_not_resent_soon() {
    let mut db = Store::default();
    let now = 1_000_000;
    let first = db.add(
        report(Kind::GameCrash, "g1", "crash in pid 41"),
        None,
        true,
        now,
    );
    assert_eq!(first.status, Status::Queued);
    // Same problem again before sending: one report, counted twice, same id.
    let again = db.add(
        report(Kind::GameCrash, "g1", "crash in pid 977"),
        None,
        true,
        now + 5,
    );
    assert_eq!(again.report.id, first.report.id);
    assert_eq!(again.report.count, 2);
    assert_eq!(db.entries.len(), 1);
    // Another game or cause is another problem.
    db.add(
        report(Kind::GameCrash, "g2", "crash in pid 41"),
        None,
        true,
        now,
    );
    db.add(
        report(Kind::LaunchFailed, "g1", "crash in pid 41"),
        None,
        true,
        now,
    );
    assert_eq!(db.entries.len(), 3);

    db.mark_sent(&first.report.id, now + 10);
    let repeat = db.add(
        report(Kind::GameCrash, "g1", "crash in pid 5"),
        None,
        true,
        now + 60,
    );
    assert_eq!(repeat.status, Status::Sent);
    assert_eq!(repeat.repeats, 1);
    assert_eq!(db.entries.len(), 3);
    assert!(!db.queued().contains(&first.report.id));
    // A day later it is sent again.
    let later = db.add(
        report(Kind::GameCrash, "g1", "crash in pid 5"),
        None,
        true,
        now + 10 + store::REPEAT_WINDOW_SECS,
    );
    assert_eq!(later.status, Status::Queued);
    assert_ne!(later.report.id, first.report.id);

    // Switched off: kept, but not queued.
    let off = db.add(report(Kind::AppPanic, "", "boom"), None, false, now);
    assert_eq!(off.status, Status::Off);
    assert!(!db.queued().contains(&off.report.id));
}

#[test]
fn queue_and_sending_are_limited() {
    let mut db = Store::default();
    for i in 0..(store::MAX_ENTRIES + 10) {
        db.add(
            report(Kind::GameCrash, &format!("g{i}"), "x"),
            None,
            true,
            i as i64,
        );
    }
    assert_eq!(db.entries.len(), store::MAX_QUEUED);
    assert_eq!(db.queued().len(), store::MAX_QUEUED);
    // Oldest first, and the newest are the ones kept.
    let newest = &db.entries[0].report.id;
    assert_eq!(db.queued().last(), Some(newest));

    let now = 50_000;
    for _ in 0..store::SENDS_PER_HOUR {
        assert!(db.may_send(now));
        db.sent.push(now);
    }
    assert!(!db.may_send(now + 10));
    assert!(db.may_send(now + 3600));
}

#[test]
fn signatures_ignore_numbers() {
    assert_eq!(
        store::normalize("Segmentation fault at 0x7f3a2b1c00 (pid 4123)"),
        "segmentation fault at # (pid #)"
    );
    let a = report(Kind::GameCrash, "g", "fault at 0x7f3a2b1c00 (pid 4123)");
    let b = report(Kind::GameCrash, "g", "fault at 0x55e1aa0000 (pid 977)");
    assert_eq!(store::signature(&a), store::signature(&b));
}

#[test]
fn exits_worth_reporting() {
    use system::classify_exit as c;
    assert_eq!(c(Some(1), None, 0.8, false), Some(Kind::GameExit));
    assert_eq!(c(Some(0), None, 3.0, false), Some(Kind::GameExit));
    assert_eq!(c(Some(1), None, 0.8, true), None);
    assert_eq!(c(None, Some(11), 600.0, false), Some(Kind::GameCrash));
    assert_eq!(c(Some(139), None, 600.0, false), Some(Kind::GameCrash));
    assert_eq!(
        c(Some(0xC000_0005_u32 as i32), None, 600.0, false),
        Some(Kind::GameCrash)
    );
    assert_eq!(c(Some(1), None, 600.0, false), None);
    assert_eq!(c(Some(0), None, 600.0, false), None);
    assert_eq!(c(None, Some(15), 600.0, false), None);
    assert_eq!(system::signal_name(11), "SIGSEGV");
    assert_eq!(system::signal_name(64), "signal 64");
}

#[test]
fn reads_system_facts_and_log_tails() {
    assert_eq!(
        system::pretty_name("NAME=Arch\nPRETTY_NAME=\"Arch Linux\"\n").as_deref(),
        Some("Arch Linux")
    );
    assert_eq!(system::pretty_name("NAME=x\n"), None);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.log");
    let text: String = (0..1000).map(|i| format!("line {i}\n")).collect();
    std::fs::write(&path, &text).unwrap();
    let tail = system::tail(&path, 3, 1 << 20).unwrap();
    assert_eq!(tail, "line 997\nline 998\nline 999\n");
    // Reading only the end never returns a cut first line.
    let tail = system::tail(&path, 1000, 30).unwrap();
    assert!(tail.lines().all(|l| l.starts_with("line ")), "{tail}");
    assert!(system::tail(&dir.path().join("nope"), 3, 10).is_none());

    let app_log = "[a][INFO] fine\n[b][WARN] careful\n[c][INFO] game_7 started\n[d][INFO] other\n";
    assert_eq!(
        system::app_log_lines(app_log, Some("game_7"), 10),
        "[b][WARN] careful\n[c][INFO] game_7 started\n"
    );
}

#[test]
fn details_read_like_the_server_page() {
    let mut problem = Problem::new(Kind::GameExit).game("game_1", Some("ver_1"));
    problem.exit_code = Some(1);
    problem.runtime_seconds = Some(0.8);
    problem.runner = Some(("umu".into(), None));
    let report = build(
        &problem,
        &Facts::default(),
        Some(UMU_LOG),
        None,
        &Redactor::default(),
    );
    let text = commands::details(&report, Some("Some Game"));
    assert!(text.starts_with("Ferric problem report\nGame closed right after starting\n"));
    assert!(text.contains("Game: Some Game (game_1, version ver_1)\n"));
    assert!(text.contains("Exit: code 1 after 0.8 s\n"));
    assert!(text.contains("Likely cause: Your system's umu-launcher"));
    assert!(text.contains("--- Game log (last lines) ---\nTraceback"));
}
