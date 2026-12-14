//! Console games (server platforms like `switch` or `gamecube`) played through
//! an emulator installed on this computer.
//!
//! The emulator is found from Settings (a program the user picked), `PATH` or
//! a Flatpak install. The version's launch file is the ROM / disc image.
//! Saves are synced through the normal cloud-save code using each emulator's
//! own layout (see [`saves`]); they need the game's title ID from the server
//! for most systems.

mod defs;
mod saves;

use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
};

use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tokio::process::Command;

pub use defs::{is_rom_extension, system_for_extension, system_name, systems};

use crate::{
    api::Game,
    error::{Error, Result},
    state::AppState,
};

/// Emulator id → program picked in Settings, kept here so save and launch
/// code can use it without the app state. Updated by [`set_overrides`].
static OVERRIDES: std::sync::LazyLock<parking_lot::RwLock<BTreeMap<String, String>>> =
    std::sync::LazyLock::new(Default::default);

pub fn set_overrides(map: BTreeMap<String, String>) {
    *OVERRIDES.write() = map;
}

fn overrides() -> BTreeMap<String, String> {
    OVERRIDES.read().clone()
}

/// Whether builds for `platform` run through an emulator.
pub fn is_emulated(platform: &str) -> bool {
    systems().contains(&platform)
}

/// How to start an emulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    Path(PathBuf),
    Flatpak(&'static str),
}

impl Program {
    fn describe(&self) -> String {
        match self {
            Program::Path(p) => p.display().to_string(),
            Program::Flatpak(id) => format!("Flatpak {id}"),
        }
    }
}

/// Where the emulator for each id was found (`overrides`: id → picked program).
fn find(
    e: &defs::Emulator,
    overrides: &BTreeMap<String, String>,
) -> Option<(Program, &'static str)> {
    if let Some(p) = overrides
        .get(e.id)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some((Program::Path(p), "Settings"));
    }
    for name in e.programs {
        for candidate in [name.to_string(), format!("{name}.exe")] {
            if let Some(p) = find_in_path(&candidate) {
                return Some((Program::Path(p), "PATH"));
            }
        }
    }
    if let Some(id) = e.flatpak.filter(|id| flatpak_installed(id)) {
        return Some((Program::Flatpak(id), "Flatpak"));
    }
    None
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn flatpak_installed(id: &str) -> bool {
    let user = dirs::data_dir().map(|d| d.join("flatpak/app").join(id));
    let system = Some(PathBuf::from("/var/lib/flatpak/app").join(id));
    [user, system].into_iter().flatten().any(|p| p.is_dir())
}

/// The emulator that will play `system`, preferred first among those found.
fn pick(
    system: &str,
    overrides: &BTreeMap<String, String>,
) -> Option<(&'static defs::Emulator, Program)> {
    defs::for_system(system).find_map(|e| find(e, overrides).map(|(p, _)| (e, p)))
}

fn base(b: defs::Base) -> Option<PathBuf> {
    match b {
        defs::Base::Data => dirs::data_dir(),
        defs::Base::Config => dirs::config_dir(),
        defs::Base::Home => dirs::home_dir(),
        defs::Base::Documents => dirs::document_dir(),
    }
}

/// The emulator's data folder: the first candidate that exists (Flatpak
/// ones first for a Flatpak), else the first candidate.
fn data_dir(e: &defs::Emulator, program: &Program) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = e
        .data
        .iter()
        .filter_map(|defs::Data(b, rel)| base(*b).map(|root| root.join(rel)))
        .collect();
    if matches!(program, Program::Flatpak(_)) {
        candidates.sort_by_key(|p| !p.to_string_lossy().contains(".var/app"));
    }
    candidates
        .iter()
        .find(|p| p.is_dir())
        .or(candidates.first())
        .cloned()
}

fn retroarch_core(system: &str, data: Option<&Path>) -> Option<PathBuf> {
    let mut dirs_: Vec<PathBuf> = data.map(|d| vec![d.join("cores")]).unwrap_or_default();
    if let Some(h) = dirs::home_dir() {
        dirs_.push(h.join(".var/app/org.libretro.RetroArch/config/retroarch/cores"));
    }
    for d in [
        "/usr/lib/libretro",
        "/usr/lib/x86_64-linux-gnu/libretro",
        "/usr/local/lib/libretro",
    ] {
        dirs_.push(PathBuf::from(d));
    }
    let ext = if cfg!(windows) {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    defs::retroarch_cores(system).iter().find_map(|core| {
        dirs_
            .iter()
            .map(|d| d.join(format!("{core}_libretro.{ext}")))
            .find(|p| p.is_file())
    })
}

/// The command that plays `rom` (a `system` game) with the best emulator found.
pub fn command(system: &str, rom: &Path) -> Result<Command> {
    let (e, program) = pick(system, &overrides()).ok_or_else(|| {
        let names: Vec<&str> = defs::for_system(system).map(|e| e.name).collect();
        Error::invalid(format!(
            "This is a {} game. Install {} (or set where it is under Settings → Emulators) to play it.",
            system_name(system),
            names.join(" or ")
        ))
    })?;
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    match e.args {
        defs::Args::Rom(flags) => args.extend(flags.iter().map(Into::into)),
        defs::Args::RetroArch => {
            let core = retroarch_core(system, data_dir(e, &program).as_deref()).ok_or_else(|| {
                Error::invalid(format!(
                    "RetroArch needs a core for {} games. Install one of: {} (RetroArch → Online Updater → Core Downloader).",
                    system_name(system),
                    defs::retroarch_cores(system).join(", ")
                ))
            })?;
            args.push("-L".into());
            args.push(core.into());
        }
    }
    args.push(rom.into());
    let mut cmd = match &program {
        Program::Path(p) => Command::new(p),
        Program::Flatpak(id) => {
            let mut c = Command::new("flatpak");
            c.arg("run");
            // Let the sandboxed emulator read the game's folder.
            if let Some(dir) = rom.parent() {
                c.arg(format!("--filesystem={}:ro", dir.display()));
            }
            c.arg(id);
            c
        }
    };
    cmd.args(args);
    Ok(cmd)
}

/// Absolute save locations (with wildcards) for a console game, for the
/// emulator that would play it. Empty if none is found or saves can't be
/// matched to one game.
pub fn save_templates(game: &Game, system: &str) -> Vec<String> {
    let Some((e, program)) = pick(system, &overrides()) else {
        return Vec::new();
    };
    let Some(data) = data_dir(e, &program) else {
        return Vec::new();
    };
    let rom = game
        .versions
        .iter()
        .find(|v| v.platform == system)
        .and_then(|v| v.launch_command.as_deref())
        .and_then(|l| crate::launcher::split_command(l, |_| false))
        .map(|(program, _)| PathBuf::from(program))
        .unwrap_or_default();
    saves::templates(e.id, system, &data, game.title_id.as_deref(), &rom)
}

#[derive(Serialize)]
pub struct EmulatorView {
    id: &'static str,
    name: &'static str,
    systems: Vec<&'static str>,
    /// Where it was found, or `None`.
    program: Option<String>,
    source: Option<&'static str>,
    picked: Option<String>,
}

#[tauri::command]
pub fn emulators_get(state: State<'_, AppState>) -> Vec<EmulatorView> {
    let overrides = state.settings().emulators;
    defs::ALL
        .iter()
        .map(|e| {
            let found = find(e, &overrides);
            EmulatorView {
                id: e.id,
                name: e.name,
                systems: e.systems.iter().map(|s| system_name(s)).collect(),
                program: found.as_ref().map(|(p, _)| p.describe()),
                source: found.map(|(_, s)| s),
                picked: overrides.get(e.id).cloned(),
            }
        })
        .collect()
}

/// Lets the user pick an emulator's program (`None` clears the choice).
#[tauri::command]
pub async fn emulator_pick(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    clear: bool,
) -> Result<Vec<EmulatorView>> {
    if defs::by_id(&id).is_none() {
        return Err(Error::invalid("Unknown emulator."));
    }
    let path = if clear {
        None
    } else {
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog().file().pick_file(move |p| {
            let _ = tx.send(p);
        });
        match rx
            .await
            .map_err(|e| Error::Internal(e.to_string()))?
            .and_then(|p| p.into_path().ok())
        {
            Some(p) => Some(p.display().to_string()),
            None => return Ok(emulators_get(state)),
        }
    };
    let settings = state.update_settings(|s| {
        match path {
            Some(p) => s.emulators.insert(id.clone(), p),
            None => s.emulators.remove(&id),
        };
        Ok(())
    })?;
    set_overrides(settings.emulators);
    Ok(emulators_get(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_and_extensions() {
        assert!(is_emulated("gamecube") && is_emulated("switch") && !is_emulated("linux"));
        assert_eq!(system_for_extension("sfc"), Some("snes"));
        assert!(is_rom_extension("iso"));
        assert!(defs::by_id("dolphin").is_some_and(|e| e.systems.contains(&"wii")));
    }
}
