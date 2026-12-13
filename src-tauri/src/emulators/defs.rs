//! The emulators Ferric knows: how to find them, how to start a game, where
//! they keep their files. Adding one is adding an entry here (and its save
//! layout in `saves.rs`).

/// How a system's games are started with an emulator.
pub struct Emulator {
    pub id: &'static str,
    pub name: &'static str,
    /// Systems (server platform names) it plays.
    pub systems: &'static [&'static str],
    /// Program names to look for on `PATH` (Linux/macOS).
    pub programs: &'static [&'static str],
    /// Flatpak application id, if there is one.
    pub flatpak: Option<&'static str>,
    /// Folders (relative to the matching base) where it keeps its data, most
    /// likely first. The first that exists is used.
    pub data: &'static [Data],
    pub args: Args,
}

#[derive(Clone, Copy)]
pub enum Base {
    /// `$XDG_DATA_HOME` / `%APPDATA%`.
    Data,
    /// `$XDG_CONFIG_HOME` / `%APPDATA%`.
    Config,
    /// The home folder (`~/.var/app/...` for Flatpaks, `Documents` on Windows).
    Home,
    /// The Documents folder.
    Documents,
}

pub struct Data(pub Base, pub &'static str);

#[derive(Clone, Copy)]
pub enum Args {
    /// `<program> <flags...> <rom>`.
    Rom(&'static [&'static str]),
    /// RetroArch: `-L <core> <rom>`, core picked per system.
    RetroArch,
}

pub const ALL: &[Emulator] = &[
    Emulator {
        id: "eden",
        name: "Eden",
        systems: &["switch"],
        programs: &["eden", "Eden"],
        flatpak: None,
        data: &[Data(Base::Data, "eden")],
        args: Args::Rom(&["-g"]),
    },
    Emulator {
        id: "ryujinx",
        name: "Ryujinx",
        systems: &["switch"],
        programs: &["ryujinx", "Ryujinx"],
        flatpak: Some("io.github.ryubing.Ryujinx"),
        data: &[Data(Base::Config, "Ryujinx")],
        args: Args::Rom(&[]),
    },
    Emulator {
        id: "dolphin",
        name: "Dolphin",
        systems: &["gamecube", "wii"],
        programs: &["dolphin-emu", "Dolphin"],
        flatpak: Some("org.DolphinEmu.dolphin-emu"),
        data: &[
            Data(Base::Data, "dolphin-emu"),
            Data(Base::Home, ".dolphin-emu"),
            Data(
                Base::Home,
                ".var/app/org.DolphinEmu.dolphin-emu/data/dolphin-emu",
            ),
            Data(Base::Documents, "Dolphin Emulator"),
            Data(Base::Config, "Dolphin Emulator"),
        ],
        args: Args::Rom(&["-b", "-e"]),
    },
    Emulator {
        id: "retroarch",
        name: "RetroArch",
        systems: &[
            "nes", "snes", "n64", "gb", "gbc", "gba", "nds", "genesis", "ps1", "psp",
        ],
        programs: &["retroarch", "RetroArch"],
        flatpak: Some("org.libretro.RetroArch"),
        data: &[
            Data(Base::Config, "retroarch"),
            Data(
                Base::Home,
                ".var/app/org.libretro.RetroArch/config/retroarch",
            ),
            Data(Base::Config, "RetroArch"),
        ],
        args: Args::RetroArch,
    },
    Emulator {
        id: "ppsspp",
        name: "PPSSPP",
        systems: &["psp"],
        programs: &["PPSSPPSDL", "ppsspp", "PPSSPPQt"],
        flatpak: Some("org.ppsspp.PPSSPP"),
        data: &[
            Data(Base::Config, "ppsspp"),
            Data(Base::Home, ".var/app/org.ppsspp.PPSSPP/config/ppsspp"),
            Data(Base::Documents, "PPSSPP"),
        ],
        args: Args::Rom(&[]),
    },
    Emulator {
        id: "duckstation",
        name: "DuckStation",
        systems: &["ps1"],
        programs: &["duckstation-qt", "duckstation"],
        flatpak: Some("org.duckstation.DuckStation"),
        data: &[
            Data(Base::Data, "duckstation"),
            Data(Base::Documents, "DuckStation"),
        ],
        args: Args::Rom(&["-batch", "--"]),
    },
    Emulator {
        id: "pcsx2",
        name: "PCSX2",
        systems: &["ps2"],
        programs: &["pcsx2-qt", "pcsx2"],
        flatpak: Some("net.pcsx2.PCSX2"),
        data: &[Data(Base::Config, "PCSX2"), Data(Base::Documents, "PCSX2")],
        args: Args::Rom(&["-batch", "--"]),
    },
];

/// RetroArch cores per system, best first (file names without the
/// `_libretro.so`/`.dll` suffix).
pub fn retroarch_cores(system: &str) -> &'static [&'static str] {
    match system {
        "nes" => &["mesen", "nestopia", "fceumm"],
        "snes" => &["snes9x", "bsnes", "snes9x2010"],
        "n64" => &["mupen64plus_next", "parallel_n64"],
        "gb" | "gbc" => &["gambatte", "sameboy", "mgba"],
        "gba" => &["mgba", "vba_next"],
        "nds" => &["melondsds", "melonds", "desmume"],
        "genesis" => &["genesis_plus_gx", "picodrive"],
        "ps1" => &[
            "swanstation",
            "mednafen_psx_hw",
            "mednafen_psx",
            "pcsx_rearmed",
        ],
        "psp" => &["ppsspp"],
        _ => &[],
    }
}

/// Systems Ferric can play with some emulator.
pub fn systems() -> Vec<&'static str> {
    let mut out: Vec<&str> = Vec::new();
    for e in ALL {
        for s in e.systems {
            if !out.contains(s) {
                out.push(s);
            }
        }
    }
    out
}

/// Emulators for `system`, preferred first.
pub fn for_system(system: &str) -> impl Iterator<Item = &'static Emulator> + '_ {
    ALL.iter().filter(move |e| e.systems.contains(&system))
}

pub fn by_id(id: &str) -> Option<&'static Emulator> {
    ALL.iter().find(|e| e.id == id)
}

/// Human name of a system.
pub fn system_name(system: &str) -> &'static str {
    match system {
        "switch" => "Nintendo Switch",
        "gamecube" => "GameCube",
        "wii" => "Wii",
        "nes" => "NES",
        "snes" => "SNES",
        "n64" => "Nintendo 64",
        "gb" => "Game Boy",
        "gbc" => "Game Boy Color",
        "gba" => "Game Boy Advance",
        "nds" => "Nintendo DS",
        "genesis" => "Genesis / Mega Drive",
        "ps1" => "PlayStation",
        "ps2" => "PlayStation 2",
        "psp" => "PSP",
        _ => "Unknown system",
    }
}

/// File extensions of games for each system (lower case), for upload guesses.
pub fn system_for_extension(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "nsp" | "xci" => "switch",
        "gcm" | "gcz" => "gamecube",
        "wbfs" | "wad" => "wii",
        "nes" => "nes",
        "sfc" | "smc" => "snes",
        "z64" | "n64" | "v64" => "n64",
        "gb" => "gb",
        "gbc" => "gbc",
        "gba" => "gba",
        "nds" => "nds",
        "md" | "gen" | "smd" => "genesis",
        "pbp" | "cso" => "psp",
        _ => return None,
    })
}

/// Extensions that are a game image for some system but don't say which.
pub fn is_rom_extension(ext: &str) -> bool {
    system_for_extension(ext).is_some()
        || matches!(
            ext,
            "iso" | "rvz" | "ciso" | "chd" | "cue" | "bin" | "m3u" | "zip" | "7z"
        )
}
