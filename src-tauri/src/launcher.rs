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
    time::Instant,
};

use chrono::{SecondsFormat, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{PlaytimeReport, Version},
    compat::{self, Runner},
    error::{Error, Result},
    fsutil,
    installs::InstallRecord,
    paths,
    state::AppState,
};

const MAX_SESSION_SECS: u64 = 7 * 24 * 60 * 60;

/// Running games, keyed by game id. The token stops the game.
#[derive(Default)]
pub struct Running(Mutex<HashMap<String, CancellationToken>>);

impl Running {
    pub fn is_running(&self, game_id: &str) -> bool {
        self.0.lock().contains_key(game_id)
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
    dir: PathBuf,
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
        let mut cmd = match &self.compat {
            None => native_command(&self.dir, &exe, args),
            Some(c) => compat::command(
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
        if let Some(c) = &self.compat {
            if !stop.is_cancelled() {
                if let Some(mut w) = compat::wineserver(&c.runner, &c.prefix, "-w") {
                    w.stdout(Stdio::null()).stderr(Stdio::null());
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
                    let _ = k.stdout(Stdio::null()).stderr(Stdio::null()).status().await;
                }
            }
        }
        Ok(status)
    }
}

pub fn launch(app: &AppHandle, game_id: &str) -> Result<()> {
    let state = app.state::<AppState>();
    if state.running.is_running(game_id) {
        return Err(Error::invalid("The game is already running."));
    }
    if state.downloads.state_of(game_id).is_some() {
        return Err(Error::invalid("Wait for the download to finish first."));
    }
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

    let plan = Plan::new(&state, &record, version)?;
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
    state
        .running
        .0
        .lock()
        .insert(game_id.to_string(), stop.clone());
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
        let started_at = Utc::now();
        let clock = Instant::now();
        plan.wait(&mut child, &stop).await?;
        Ok(Some((started_at, clock.elapsed().as_secs())))
    }
    .await;

    state.running.0.lock().remove(&game_id);
    let _ = app.emit("library:changed", ());
    match result {
        Ok(Some((started_at, secs))) => {
            let report = PlaytimeReport {
                game_id,
                started_at: started_at.to_rfc3339_opts(SecondsFormat::Secs, true),
                duration_seconds: secs.min(MAX_SESSION_SECS),
            };
            report_playtime(&state, report).await;
        }
        Ok(None) => {}
        Err(e) => {
            log::error!("game {game_id} failed: {e}");
            let _ = app.emit(
                "game:error",
                GameError {
                    game_id,
                    message: e.to_string(),
                },
            );
        }
    }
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

/// `launch_command` / `setup_command`: the first word is a program path
/// relative to the install folder, the rest are arguments (per the API docs).
fn parse_command(dir: &Path, command_line: &str) -> Result<(PathBuf, Vec<String>)> {
    let mut words = command_line.split_whitespace();
    let program = words
        .next()
        .ok_or_else(|| Error::invalid("Empty launch command."))?;
    let program = dir.join(paths::safe_relative(&program.replace('\\', "/"))?);
    Ok((program, words.map(String::from).collect()))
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
            Err(e) if e.is_api("bad_request") => {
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
            Err(e) if e.is_api("bad_request") => {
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

        let cmd = native_command(Path::new("/games/x"), &exe, vec!["-a".into()]);
        assert_eq!(cmd.as_std().get_current_dir(), Some(Path::new("/games/x")));
    }
}
