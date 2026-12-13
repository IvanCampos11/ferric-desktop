//! Where each emulator keeps a game's saves, as absolute paths (with
//! wildcards) that the normal cloud-save code syncs.
//!
//! - **Eden** (Switch): `nand/user/save/0000000000000000/<profile>/<title id>`,
//!   the folder its "Open Save Data Location" opens.
//! - **Dolphin**: GameCube memory cards in GCI-folder mode,
//!   `GC/<region>/Card A|B/<maker>-<id>-*.gci`; Wii saves in
//!   `Wii/title/00010000/<hex id>/data`.
//! - **RetroArch**: `saves/<rom name>.*` (also with per-core sub-folders).
//! - **PPSSPP**: `PSP/SAVEDATA/<disc id>*`.
//!
//! Ryujinx (numbered save folders), DuckStation and PCSX2 (memory cards
//! shared between games) aren't synced: their saves stay on the computer.

use std::path::Path;

/// Save locations for a game, or empty if this emulator's saves can't be
/// matched to one game (or the title ID they need is missing).
pub fn templates(
    emulator: &str,
    system: &str,
    data: &Path,
    title_id: Option<&str>,
    rom: &Path,
) -> Vec<String> {
    let d = data.display().to_string().replace('\\', "/");
    let id = title_id
        .map(|t| t.trim().to_ascii_uppercase())
        .filter(|t| !t.is_empty());
    match (emulator, id) {
        ("eden", Some(id)) => vec![format!(
            "{d}/nand/user/save/0000000000000000/*/{}",
            esc(&id)
        )],
        ("dolphin", Some(id)) if system == "gamecube" && id.len() == 6 => {
            let (game, maker) = id.split_at(4);
            vec![format!(
                "{d}/GC/*/Card [AB]/{}-{}-*.gci",
                esc(maker),
                esc(game)
            )]
        }
        ("dolphin", Some(id)) if system == "wii" && id.len() >= 4 => {
            let hex: String = id.as_bytes()[..4]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            vec![format!("{d}/Wii/title/00010000/{hex}/data")]
        }
        ("ppsspp", Some(id)) => vec![format!("{d}/PSP/SAVEDATA/{}*", esc(&id.replace('-', "")))],
        ("retroarch", _) => {
            let Some(stem) = rom.file_stem().map(|s| esc(&s.to_string_lossy())) else {
                return Vec::new();
            };
            vec![
                format!("{d}/saves/{stem}.*"),
                format!("{d}/saves/*/{stem}.*"),
            ]
        }
        _ => Vec::new(),
    }
}

/// Escapes glob characters that can appear in names (`[!]` in ROM names...).
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '*' | '?' | '[' | ']' | '{' | '}' => {
                out.push('[');
                out.push(c);
                out.push(']');
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_layouts() {
        let d = Path::new("/home/u/.local/share/eden");
        assert_eq!(
            templates(
                "eden",
                "switch",
                d,
                Some("0100f2c0115b6000"),
                Path::new("x.nsp")
            ),
            ["/home/u/.local/share/eden/nand/user/save/0000000000000000/*/0100F2C0115B6000"]
        );
        assert!(templates("eden", "switch", d, None, Path::new("x.nsp")).is_empty());
        let d = Path::new("/d");
        assert_eq!(
            templates("dolphin", "gamecube", d, Some("GALE01"), Path::new("g.iso")),
            ["/d/GC/*/Card [AB]/01-GALE-*.gci"]
        );
        assert_eq!(
            templates("dolphin", "wii", d, Some("RMGE01"), Path::new("g.iso")),
            ["/d/Wii/title/00010000/524d4745/data"]
        );
        assert_eq!(
            templates(
                "retroarch",
                "snes",
                d,
                None,
                Path::new("Some Game (USA) [!].sfc")
            ),
            [
                "/d/saves/Some Game (USA) [[]![]].*",
                "/d/saves/*/Some Game (USA) [[]![]].*"
            ]
        );
        assert_eq!(
            templates("ppsspp", "psp", d, Some("ULUS-10041"), Path::new("g.iso")),
            ["/d/PSP/SAVEDATA/ULUS10041*"]
        );
        assert!(templates("pcsx2", "ps2", d, Some("SLUS-20062"), Path::new("g.iso")).is_empty());
    }
}
