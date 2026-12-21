//! Starting games, tracking how long they run, and reporting playtime.
//!
//! Native builds run directly. Windows builds on Linux run through the
//! compatibility tool picked by `compat` (umu-launcher/Proton/Wine), inside
//! the game's own prefix. Output goes to `<data dir>/logs/<game folder>.log`,
//! which is the first place to look when a game won't start.
//!
//! Emits `game:error` (`{ game_id, message }`) and `library:changed`.

use std::{
    collections::HashMap,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
};

use chrono::{SecondsFormat, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{self, PlaytimeReport, Version},
    cloudsaves,
    compat::{self, Runner},
    error::{Error, Result},
    fsutil,
    installs::InstallRecord,
    paths, sessions,
    state::AppState,
};

const MAX_SESSION_SECS: u64 = 7 * 24 * 60 * 60;

/// Running games, keyed by game id. The token stops the game.
#[derive(Default)]
pub struct Running(Mutex<HashMap<String, CancellationToken>>);

impl Running {
    pub fn insert(&self, game_id: &str, stop: CancellationToken) {
        self.0.lock().insert(game_id.to_string(), stop);
    }

    pub fn remove(&self, game_id: &str) {
        self.0.lock().remove(game_id);
    }

    pub fn is_running(&self, game_id: &str) -> bool {
        self.0.lock().contains_key(game_id)
    }

    /// Whether any game is running.
    pub fn any(&self) -> bool {
        !self.0.lock().is_empty()
    }

    pub fn stop(&self, game_id: &str) -> bool {
        self.0
            .lock()
            .get(game_id)
            .map(CancellationToken::cancel)
            .is_some()
    }
}

#[derive(Clone, Serialize)]
struct GameError {
    game_id: String,
    message: String,
}

/// How to start programs for one installed game.
struct Plan {
    game_id: String,
    dir: PathBuf,
    /// Console builds: the system, played through an emulator.
    system: Option<String>,
    log: PathBuf,
    compat: Option<CompatPlan>,
}

struct CompatPlan {
    runner: Runner,
    prefix: PathBuf,
    steam_app_id: Option<u64>,
}

impl Plan {
    fn new(state: &AppState, record: &InstallRecord, version: &Version) -> Result<Self> {
        let folder = record
            .install_dir
            .file_name()
            .map_or("game".into(), |n| n.to_string_lossy().into_owned());
        let compat = if compat::needs_compat(&version.platform) {
            let tools = compat::detect(&state.paths.compat_tools());
            let choice = record.compat_tool.clone().or(state.settings().compat_tool);
            let prefix = match &record.prefix_dir {
                Some(p) => p.clone(),
                None => {
                    let p = compat::default_prefix(&state.paths.data, &record.game);
                    let p2 = p.clone();
                    state
                        .installs
                        .lock()
                        .update(&record.game.id, |r| r.prefix_dir = Some(p2))?;
                    p
                }
            };
            Some(CompatPlan {
                runner: compat::resolve(&tools, choice.as_deref())?,
                prefix,
                steam_app_id: record.game.steam_app_id,
            })
        } else {
            None
        };
        Ok(Self {
            game_id: record.game.id.clone(),
            system: crate::emulators::is_emulated(&version.platform)
                .then(|| version.platform.clone()),
            dir: record.install_dir.clone(),
            log: state.paths.data.join("logs").join(format!("{folder}.log")),
            compat,
        })
    }

    /// Builds the command for a `launch_command`/`setup_command` line.
    fn command(&self, line: &str) -> Result<Command> {
        let (exe, args) = parse_command(&self.dir, line)?;
        if !exe.exists() {
            return Err(Error::invalid(format!(
                "{} is missing from the install folder. Try \"Verify files\".",
                exe.strip_prefix(&self.dir).unwrap_or(&exe).display()
            )));
        }
        let mut cmd = match (&self.system, &self.compat) {
            // Console game: the launch file is the ROM, opened by an emulator.
            (Some(system), _) => {
                let mut c = crate::emulators::command(system, &exe)?;
                c.current_dir(&self.dir);
                c
            }
            (None, None) => native_command(&self.dir, &exe, args),
            (None, Some(c)) => compat::command(
                &c.runner,
                compat::Launch {
                    exe: &exe,
                    args,
                    // Windows games expect to start in their own folder.
                    cwd: exe.parent().unwrap_or(&self.dir),
                    prefix_root: &c.prefix,
                    steam_app_id: c.steam_app_id,
                },
            )?,
        };
        cmd.stdin(Stdio::null());
        // Inherited by everything the game starts, so it can be found later.
        cmd.env(crate::sessions::ENV_GAME_ID, &self.game_id);
        match open_log(&self.log) {
            Ok((out, err)) => {
                cmd.stdout(out).stderr(err);
            }
            Err(e) => {
                log::warn!("no launch log: {e}");
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
            }
        }
        // Inherited by everything the game starts, so it can be found later.
        cmd.env(crate::sessions::ENV_GAME_ID, &self.game_id);
        Ok(cmd)
    }

    /// Waits for a program to finish. With Proton/Wine that also means every
    /// Windows process in the prefix (launchers often hand off to the real game
    /// and exit). `stop` kills everything.
    async fn wait(&self, child: &mut Child, stop: &CancellationToken) -> Result<ExitStatus> {
        let status = wait(child, stop).await?;
        if let Some(c) = &self.compat {
            if !stop.is_cancelled() {
                if let Some(mut w) = compat::wineserver(&c.runner, &c.prefix, "-w") {
                    w.stdout(Stdio::null()).stderr(Stdio::null());
                    crate::hostenv::apply(&mut w);
                    if let Ok(mut waiter) = w.spawn() {
                        tokio::select! {
                            _ = waiter.wait() => {}
                            _ = stop.cancelled() => { let _ = waiter.kill().await; }
                        }
                    }
                }
            }
            if stop.is_cancelled() {
                if let Some(mut k) = compat::wineserver(&c.runner, &c.prefix, "-k") {
                    crate::hostenv::apply(&mut k);
                    let _ = k.stdout(Stdio::null()).stderr(Stdio::null()).status().await;
                }
            }
        }
        Ok(status)
    }
}

/// What `launch` did.
#[derive(Debug, Serialize)]
pub struct Launched {
    /// Local and cloud saves both changed: nothing was started. The player
    /// picks a side (`cloudsaves::resolve`) and launches again.
    pub conflict: Option<cloudsaves::Conflict>,
    /// Something worth telling the player (saves restored, sync skipped...).
    pub notice: Option<String>,
    /// Syncing saves failed in a way that makes playing now risky: nothing
    /// was started. The player can retry, or launch without syncing.
    pub sync_failed: Option<String>,
}

/// Syncs cloud saves (when `sync`), then starts the game.
pub async fn launch(app: &AppHandle, game_id: &str, sync: bool) -> Result<Launched> {
    let state = app.state::<AppState>();
    check_can_launch(&state, game_id)?;
    let mut notice = None;
    if sync {
        match cloudsaves::before_launch(&state, game_id).await? {
            cloudsaves::Prepared::Conflict(c) => {
                return Ok(Launched {
                    conflict: Some(*c),
                    notice: None,
                    sync_failed: None,
                })
            }
            cloudsaves::Prepared::Failed { message } => {
                return Ok(Launched {
                    conflict: None,
                    notice: None,
                    sync_failed: Some(message),
                })
            }
            cloudsaves::Prepared::Ready { notice: n } => notice = n,
        }
    }
    // Things may have changed while syncing (a second click, a download).
    check_can_launch(&state, game_id)?;
    start(app, &state, game_id)?;
    Ok(Launched {
        conflict: None,
        notice,
        sync_failed: None,
    })
}

fn check_can_launch(state: &AppState, game_id: &str) -> Result<()> {
    if state.running.is_running(game_id) {
        return Err(Error::invalid("The game is already running."));
    }
    if state.downloads.state_of(game_id).is_some() {
        return Err(Error::invalid("Wait for the download to finish first."));
    }
    Ok(())
}

fn start(app: &AppHandle, state: &AppState, game_id: &str) -> Result<()> {
    let record = state
        .installs
        .lock()
        .get(game_id)
        .cloned()
        .ok_or_else(|| Error::invalid("The game isn't installed."))?;
    let version = match (&record.version, &record.pending) {
        (Some(v), None) => v,
        _ => return Err(Error::invalid("Finish installing the game first.")),
    };
    let launch = version
        .launch_command
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            Error::invalid("This version has no launch command. Ask your server admin to set one.")
        })?;

    let plan = Plan::new(state, &record, version)?;
    let game_cmd = plan.command(launch)?;
    let setup_cmd = match version
        .setup_command
        .as_deref()
        .filter(|s| record.needs_setup && !s.trim().is_empty())
    {
        Some(s) => Some(plan.command(s)?),
        None => None,
    };

    // Spawn the first process now so start-up errors show up right away.
    let (first, then) = match setup_cmd {
        Some(mut setup) => (spawn(&mut setup, "the setup program")?, Some(game_cmd)),
        None => {
            let mut game_cmd = game_cmd;
            (spawn(&mut game_cmd, "the game")?, None)
        }
    };

    let stop = CancellationToken::new();
    state.running.insert(game_id, stop.clone());
    let _ = app.emit("library:changed", ());
    tauri::async_runtime::spawn(monitor(
        app.clone(),
        game_id.to_string(),
        plan,
        first,
        then,
        stop,
    ));
    Ok(())
}

async fn monitor(
    app: AppHandle,
    game_id: String,
    plan: Plan,
    mut child: Child,
    then: Option<Command>,
    stop: CancellationToken,
) {
    let state = app.state::<AppState>();
    let result: Result<_> = async {
        if let Some(mut game_cmd) = then {
            let status = plan.wait(&mut child, &stop).await?;
            if stop.is_cancelled() {
                return Ok(None);
            }
            if !status.success() {
                return Err(Error::invalid(format!(
                    "The setup program failed ({status})."
                )));
            }
            state
                .installs
                .lock()
                .update(&game_id, |r| r.needs_setup = false)?;
            child = spawn(&mut game_cmd, "the game")?;
        }
        // Fresh per session and kept with the report until the server has
        // it, so retries never count a session twice. Written to disk so a
        // restarted Ferric still knows the game is running.
        let session = sessions::Session {
            game_id: game_id.clone(),
            session_id: api::new_session_id(),
            started_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            install_dir: plan.dir.clone(),
            prefix: plan.compat.as_ref().map(|c| c.prefix.clone()),
            log: plan.log.clone(),
        };
        sessions::save(&state.paths.data, &session);
        plan.wait(&mut child, &stop).await?;
        // Launchers often start the real game and exit: keep going until
        // nothing of the game is left (Stop kills what remains).
        let matcher = sessions::Matcher::new(
            &game_id,
            &plan.dir,
            plan.compat.as_ref().map(|c| c.prefix.as_path()),
        );
        sessions::wait_until_gone(matcher, stop.clone()).await;
        Ok(Some(session))
    }
    .await;

    state.running.remove(&game_id);
    let _ = app.emit("library:changed", ());
    match result {
        Ok(Some(session)) => finish(&app, &session, Utc::now()).await,
        Ok(None) => cloudsaves::after_exit(&app, &game_id, None).await,
        Err(e) => {
            log::error!("game {game_id} failed: {e}");
            sessions::remove(&state.paths.data, &game_id);
            let _ = app.emit(
                "game:error",
                GameError {
                    game_id: game_id.clone(),
                    message: e.to_string(),
                },
            );
            // Also after a crash: the saves may still have changed. Never
            // read them while something of the game still runs and writes.
            let matcher = sessions::Matcher::new(
                &game_id,
                &plan.dir,
                plan.compat.as_ref().map(|c| c.prefix.as_path()),
            );
            sessions::wait_until_gone(matcher, CancellationToken::new()).await;
            cloudsaves::after_exit(&app, &game_id, None).await;
        }
    }
}

/// A play session is over: report its playtime, forget it, sync saves.
pub(crate) async fn finish(
    app: &AppHandle,
    session: &sessions::Session,
    ended: chrono::DateTime<Utc>,
) {
    let state = app.state::<AppState>();
    let secs = chrono::DateTime::parse_from_rfc3339(&session.started_at)
        .map(|start| (ended - start.with_timezone(&Utc)).num_seconds().max(0) as u64)
        .unwrap_or(0);
    if secs > 0 {
        let report = PlaytimeReport {
            game_id: session.game_id.clone(),
            started_at: session.started_at.clone(),
            duration_seconds: secs.min(MAX_SESSION_SECS),
            session_id: session.session_id.clone(),
        };
        report_playtime(&state, report).await;
        crate::playtime::record_local(&state, &session.game_id, secs.min(MAX_SESSION_SECS), ended);
    }
    sessions::remove(&state.paths.data, &session.game_id);
    cloudsaves::after_exit(app, &session.game_id, Some(secs)).await;
}

/// Waits for the process to exit, killing it if `stop` fires.
async fn wait(child: &mut Child, stop: &CancellationToken) -> Result<ExitStatus> {
    tokio::select! {
        status = child.wait() => Ok(status?),
        _ = stop.cancelled() => {
            let _ = child.kill().await;
            Ok(child.wait().await?)
        }
    }
}

fn spawn(cmd: &mut Command, what: &str) -> Result<Child> {
    crate::hostenv::apply(cmd);
    cmd.spawn()
        .map_err(|e| Error::invalid(format!("Couldn't start {what}: {e}")))
}

/// `launch_command` / `setup_command`: the first word is a program path
/// relative to the install folder, the rest are arguments (per the API docs).
/// Program names with spaces work quoted (`"My Game.exe" -x`) or bare
/// (`My Game.exe -x`), see [`split_command`].
fn parse_command(dir: &Path, command_line: &str) -> Result<(PathBuf, Vec<String>)> {
    let (program, args) = split_command(command_line, |p| {
        paths::safe_relative(p).is_ok_and(|rel| dir.join(rel).exists())
    })
    .ok_or_else(|| Error::invalid("Empty launch command."))?;
    let program = dir.join(paths::safe_relative(&program)?);
    Ok((program, args))
}

/// Splits a command line into its program (with `/` separators) and arguments.
///
/// A quoted first word is taken as is. Otherwise, since game executables
/// often have spaces in their names, the longest run of leading words that
/// `exists` accepts is the program; if none is, the first word is.
/// Arguments may be quoted with `"` or `'` to keep spaces in them.
pub(crate) fn split_command(
    line: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    let (program, rest) = match line.chars().next()? {
        q @ ('"' | '\'') => {
            let end = line[1..].find(q)? + 1;
            (line[1..end].to_string(), &line[end + 1..])
        }
        _ => {
            // Byte offsets where each whitespace-separated word ends.
            let ends: Vec<usize> = line
                .char_indices()
                .zip(line.chars().skip(1).map(Some).chain([None]))
                .filter(|((_, c), next)| {
                    !c.is_whitespace() && next.is_none_or(|n| n.is_whitespace())
                })
                .map(|((i, c), _)| i + c.len_utf8())
                .collect();
            let end = ends
                .iter()
                .rev()
                .copied()
                .find(|&e| exists(&line[..e].replace('\\', "/")))
                .unwrap_or(ends[0]);
            (line[..end].to_string(), &line[end..])
        }
    };
    let program = program.replace('\\', "/");
    if program.is_empty() {
        return None;
    }
    Some((program, split_args(rest)))
}

/// Whitespace-separated words; `"..."` or `'...'` keeps spaces inside one.
fn split_args(s: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_with(String::new).push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_with(String::new);
            }
            None if c.is_whitespace() => args.extend(word.take()),
            None => word.get_or_insert_with(String::new).push(c),
        }
    }
    args.extend(word);
    args
}

fn native_command(dir: &Path, program: &Path, args: Vec<String>) -> Command {
    #[cfg(target_os = "macos")]
    let mut cmd = if program.extension().is_some_and(|e| e == "app") && program.is_dir() {
        // `open -W` waits for the app to quit so playtime is tracked.
        let mut c = Command::new("open");
        c.arg("-W").arg(program).arg("--args");
        c
    } else {
        Command::new(program)
    };
    #[cfg(not(target_os = "macos"))]
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(dir);
    cmd
}

/// Truncates the game's log file and returns handles for stdout and stderr.
fn open_log(path: &Path) -> std::io::Result<(File, File)> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let out = File::create(path)?;
    let err = out.try_clone()?;
    Ok((out, err))
}

/// Sends a playtime report, or queues it on disk to retry later.
async fn report_playtime(state: &AppState, report: PlaytimeReport) {
    if let Ok(api) = state.api() {
        match api.report_playtime(&report).await {
            Ok(()) => return,
            Err(e) if is_final(&e) => {
                log::warn!("server rejected playtime report: {e}");
                return;
            }
            Err(e) => log::warn!("playtime report queued for later: {e}"),
        }
    }
    let _guard = state.playtime_lock.lock().await;
    let path = state.paths.pending_playtime();
    let mut pending: Vec<PlaytimeReport> = fsutil::read_json_or_default(&path);
    pending.push(report);
    if let Err(e) = fsutil::write_json_atomic(&path, &pending) {
        log::error!("could not save playtime report: {e}");
    }
}

/// A `400` (invalid report) or `404` (the game is gone) won't change on retry.
fn is_final(e: &Error) -> bool {
    matches!(
        e,
        Error::Api {
            status: 400 | 404,
            ..
        }
    )
}

/// Retries queued playtime reports (called when we're back online).
pub async fn flush_playtime(state: &AppState) {
    let Ok(api) = state.api() else { return };
    let _guard = state.playtime_lock.lock().await;
    let path = state.paths.pending_playtime();
    let pending: Vec<PlaytimeReport> = fsutil::read_json_or_default(&path);
    if pending.is_empty() {
        return;
    }
    let mut keep = Vec::new();
    for report in pending {
        match api.report_playtime(&report).await {
            Ok(()) => {}
            Err(e) if is_final(&e) => {
                log::warn!("dropping rejected playtime report: {e}")
            }
            Err(_) => keep.push(report),
        }
    }
    if let Err(e) = fsutil::write_json_atomic(&path, &keep) {
        log::error!("could not save playtime reports: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands_inside_install_dir() {
        let (exe, args) = parse_command(Path::new("/games/x"), "bin/game -windowed  -x").unwrap();
        assert_eq!(exe, Path::new("/games/x/bin/game"));
        assert_eq!(args, ["-windowed", "-x"]);
        let (exe, _) = parse_command(Path::new("/games/x"), "Bin\\Game.exe").unwrap();
        assert_eq!(exe, Path::new("/games/x/Bin/Game.exe"));
        assert!(parse_command(Path::new("/g"), "../evil").is_err());
        assert!(parse_command(Path::new("/g"), "/bin/sh -c x").is_err());
        assert!(parse_command(Path::new("/g"), "   ").is_err());
        assert!(parse_command(Path::new("/g"), "\"../evil game\"").is_err());

        let cmd = native_command(Path::new("/games/x"), &exe, vec!["-a".into()]);
        assert_eq!(cmd.as_std().get_current_dir(), Some(Path::new("/games/x")));
    }

    #[test]
    fn splits_programs_with_spaces() {
        let files = ["My Game.exe", "bin/Some Game/run game.exe", "Game"];
        let exists = |p: &str| files.contains(&p);
        let split = |line| split_command(line, exists).unwrap();
        assert_eq!(
            split("My Game.exe -w"),
            ("My Game.exe".into(), vec!["-w".into()])
        );
        assert_eq!(
            split("bin\\Some Game\\run game.exe"),
            ("bin/Some Game/run game.exe".into(), vec![])
        );
        // Quoted program and arguments.
        assert_eq!(
            split("\"My Game.exe\" -name \"Big Bob\" ''"),
            (
                "My Game.exe".into(),
                vec!["-name".into(), "Big Bob".into(), "".into()]
            )
        );
        // The longest existing prefix wins; unknown programs fall back to the first word.
        assert_eq!(split("Game -x"), ("Game".into(), vec!["-x".into()]));
        assert_eq!(split("Nope.exe -x"), ("Nope.exe".into(), vec!["-x".into()]));
        assert!(split_command("   ", exists).is_none());
        assert!(split_command("\"\" -x", exists).is_none());
        assert!(split_command("\"unclosed", exists).is_none());
    }
}
