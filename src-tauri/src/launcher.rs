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
    time::{Duration, Instant},
};

use chrono::{SecondsFormat, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{self, PlaytimeReport, Version},
    cloudsaves, compat,
    error::{Error, Result},
    fsutil,
    installs::InstallRecord,
    launch_options::{self, Prepared},
    problems::{self, Kind, Problem},
    sessions,
    state::AppState,
};

mod command;
mod runner;

use command::parse_command;
pub(crate) use command::{split_command, split_words};
use runner::{Compat, Emulator, Native, Program, Runner};

const MAX_SESSION_SECS: u64 = 7 * 24 * 60 * 60;

/// Running games, keyed by game id. The token stops the game.
#[derive(Default)]
pub struct Running {
    games: Mutex<HashMap<String, CancellationToken>>,
    /// Games between "Play" and their process starting (saves are syncing).
    launching: Mutex<Vec<String>>,
}

/// Marks a game as launching until dropped.
struct Launching<'a>(&'a Running, String);

impl Drop for Launching<'_> {
    fn drop(&mut self) {
        let mut launching = self.0.launching.lock();
        if let Some(i) = launching.iter().position(|g| *g == self.1) {
            launching.swap_remove(i);
        }
    }
}

impl Running {
    fn launching(&self, game_id: &str) -> Launching<'_> {
        self.launching.lock().push(game_id.to_string());
        Launching(self, game_id.to_string())
    }

    pub fn is_launching(&self, game_id: &str) -> bool {
        self.launching.lock().iter().any(|g| g == game_id)
    }

    pub fn any_launching(&self) -> bool {
        !self.launching.lock().is_empty()
    }

    /// Runs `f` unless the game is launching or running, and keeps a launch
    /// from starting meanwhile.
    pub fn unless_in_use<T>(&self, game_id: &str, f: impl FnOnce() -> T) -> Option<T> {
        let launching = self.launching.lock();
        let in_use = launching.iter().any(|g| g == game_id) || self.is_running(game_id);
        (!in_use).then(f)
    }

    pub fn insert(&self, game_id: &str, stop: CancellationToken) {
        self.games.lock().insert(game_id.to_string(), stop);
    }

    pub fn remove(&self, game_id: &str) {
        self.games.lock().remove(game_id);
    }

    pub fn is_running(&self, game_id: &str) -> bool {
        self.games.lock().contains_key(game_id)
    }

    /// Whether any game is running.
    pub fn any(&self) -> bool {
        !self.games.lock().is_empty()
    }

    pub fn stop(&self, game_id: &str) -> bool {
        self.games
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
    version_id: String,
    dir: PathBuf,
    log: PathBuf,
    runner: Box<dyn Runner>,
}

impl Plan {
    fn new(state: &AppState, record: &InstallRecord, version: &Version) -> Result<Self> {
        let folder = record
            .install_dir
            .file_name()
            .map_or("game".into(), |n| n.to_string_lossy().into_owned());
        let runner: Box<dyn Runner> = if crate::emulators::is_emulated(&version.platform) {
            Box::new(Emulator {
                system: version.platform.clone(),
            })
        } else if compat::needs_compat(&version.platform) {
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
            Box::new(Compat {
                tool: compat::resolve(&tools, choice.as_deref())?,
                prefix,
                steam_app_id: record.game.steam_app_id,
            })
        } else {
            Box::new(Native)
        };
        Ok(Self {
            game_id: record.game.id.clone(),
            version_id: version.id.clone(),
            dir: record.install_dir.clone(),
            log: state.paths.data.join("logs").join(format!("{folder}.log")),
            runner,
        })
    }

    /// Builds the command for a `launch_command`/`setup_command` line.
    fn command(&self, line: &str, options: &Prepared) -> Result<Command> {
        let (exe, args) = parse_command(&self.dir, line)?;
        if !exe.exists() {
            return Err(Error::invalid(format!(
                "{} is missing from the install folder. Try \"Verify files\".",
                exe.strip_prefix(&self.dir).unwrap_or(&exe).display()
            )));
        }
        let cmd = self.runner.command(Program {
            dir: &self.dir,
            exe: &exe,
            args,
            extra: options.args.clone(),
        })?;
        let mut cmd = options.wrap(cmd);
        // Before the player's variables, which it must not undo.
        crate::hostenv::apply(&mut cmd);
        options.set_env(&mut cmd);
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
        Ok(cmd)
    }

    /// Waits for a program to finish. With Proton/Wine that also means every
    /// Windows process in the prefix (launchers often hand off to the real game
    /// and exit). `stop` kills everything.
    async fn wait(&self, child: &mut Child, stop: &CancellationToken) -> Result<ExitStatus> {
        let status = wait(child, stop).await?;
        if !stop.is_cancelled() {
            if let Some(mut w) = self.runner.prefix_server("-w") {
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
            if let Some(mut k) = self.runner.prefix_server("-k") {
                crate::hostenv::apply(&mut k);
                let _ = k.stdout(Stdio::null()).stderr(Stdio::null()).status().await;
            }
        }
        Ok(status)
    }

    /// A problem with this game, its runner and log filled in.
    fn problem(&self, kind: Kind) -> Problem {
        let mut problem = Problem::new(kind).game(&self.game_id, Some(&self.version_id));
        problem.runner = Some(self.runner.info());
        problem.game_log = Some(self.log.clone());
        problem
    }

    /// Reports a game that closed right after starting, or crashed.
    fn report_exit(&self, status: &ExitStatus, ran: Duration, stopped: bool) {
        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(status);
        #[cfg(not(unix))]
        let signal: Option<i32> = None;
        let secs = ran.as_secs_f64();
        let Some(kind) = problems::classify_exit(status.code(), signal, secs, stopped) else {
            return;
        };
        let mut problem = self.problem(kind);
        problem.exit_code = status.code().map(i64::from);
        problem.signal = signal.map(problems::signal_name);
        problem.runtime_seconds = Some(secs);
        problems::report(problem);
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
    // Before the check, so an automatic update can't slip in after it.
    let _launching = state.running.launching(game_id);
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
    crate::moves::ensure_not_moving(state, game_id)?;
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
    spawn_game(app, state, &record, version, launch).inspect_err(|e| {
        problems::report(
            Problem::new(Kind::LaunchFailed)
                .game(game_id, Some(&version.id))
                .message(e.to_string()),
        )
    })
}

/// Plans the launch and starts the first program (setup or game).
fn spawn_game(
    app: &AppHandle,
    state: &AppState,
    record: &InstallRecord,
    version: &Version,
    launch: &str,
) -> Result<()> {
    let game_id = record.game.id.as_str();
    let plan = Plan::new(state, record, version)?;
    // For the game only: the setup program runs without them.
    let options =
        launch_options::load(&state.paths.data, game_id).prepare(launch_options::find_tool)?;
    let game_cmd = plan.command(launch, &options)?;
    let setup_cmd = match version
        .setup_command
        .as_deref()
        .filter(|s| record.needs_setup && !s.trim().is_empty())
    {
        Some(s) => Some(plan.command(s, &Prepared::default())?),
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
            prefix: plan.runner.prefix().map(Path::to_path_buf),
            log: plan.log.clone(),
        };
        sessions::save(&state.paths.data, &session);
        let started = Instant::now();
        let status = plan.wait(&mut child, &stop).await?;
        // Launchers often start the real game and exit: keep going until
        // nothing of the game is left (Stop kills what remains).
        let matcher = sessions::Matcher::new(&game_id, &plan.dir, plan.runner.prefix());
        sessions::wait_until_gone(matcher, stop.clone()).await;
        plan.report_exit(&status, started.elapsed(), stop.is_cancelled());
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
            problems::report(plan.problem(Kind::LaunchFailed).message(e.to_string()));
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
            let matcher = sessions::Matcher::new(&game_id, &plan.dir, plan.runner.prefix());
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
    cmd.spawn()
        .map_err(|e| Error::invalid(format!("Couldn't start {what}: {e}")))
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
