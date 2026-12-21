//! The decisions behind self-updating, kept free of I/O so they can be tested:
//! how this copy of Ferric was installed, which release file fits it, and
//! what the background updater should do next.

use serde::Serialize;

/// The kind of package the running binary was built into (stamped by the
/// bundler at build time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bundle {
    Deb,
    Rpm,
    /// Anything else: AppImage, NSIS/MSI, macOS, or no stamp (cargo build).
    Other,
}

/// What we found out about the running copy.
#[derive(Debug, Clone, Copy)]
pub struct Probe {
    pub linux: bool,
    /// Running from an AppImage (`$APPIMAGE` is set).
    pub appimage: bool,
    /// Inside Flatpak or Snap.
    pub sandboxed: bool,
    pub bundle: Bundle,
    /// `dpkg` / `rpm` say the running executable belongs to an installed
    /// package of that system.
    pub owned_by_dpkg: bool,
    pub owned_by_rpm: bool,
    pub has_pkexec: bool,
}

/// Why a copy can't replace itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unsupported {
    /// Flatpak or Snap: the store updates it.
    Sandboxed,
    /// Installed by something other than a .deb/.rpm/AppImage we ship (the
    /// Arch/AUR package, a build from source, a package whose files the
    /// system doesn't track).
    OtherPackageManager,
    /// A .deb/.rpm install, but there is no way to ask for the password.
    NoPasswordPrompt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    /// Windows, macOS and AppImage: replaces itself, no password.
    InPlace,
    /// Installed from our .deb: updated with `dpkg -i` through pkexec.
    Deb,
    /// Installed from our .rpm: updated with `rpm -U` through pkexec.
    Rpm,
    Unsupported(Unsupported),
}

impl InstallKind {
    pub fn can_install(self) -> bool {
        !matches!(self, Self::Unsupported(_))
    }

    /// Installing shows a system password prompt.
    pub fn needs_password(self) -> bool {
        matches!(self, Self::Deb | Self::Rpm)
    }

    /// The name shown to the webview.
    pub fn name(self) -> &'static str {
        match self {
            Self::InPlace => "in_place",
            Self::Deb => "deb",
            Self::Rpm => "rpm",
            Self::Unsupported(_) => "unsupported",
        }
    }
}

pub fn classify(p: &Probe) -> InstallKind {
    if !p.linux || p.appimage {
        return InstallKind::InPlace;
    }
    if p.sandboxed {
        return InstallKind::Unsupported(Unsupported::Sandboxed);
    }
    let (kind, owned) = match p.bundle {
        Bundle::Deb => (InstallKind::Deb, p.owned_by_dpkg),
        Bundle::Rpm => (InstallKind::Rpm, p.owned_by_rpm),
        // A source build, or a package from a distro's own recipe.
        Bundle::Other => {
            return InstallKind::Unsupported(Unsupported::OtherPackageManager);
        }
    };
    // The AUR package unpacks our .deb, so the binary says "deb" even on a
    // system without dpkg. Only trust it when dpkg/rpm really manage the file.
    if !owned {
        return InstallKind::Unsupported(Unsupported::OtherPackageManager);
    }
    if !p.has_pkexec {
        return InstallKind::Unsupported(Unsupported::NoPasswordPrompt);
    }
    kind
}

/// What the user is told when this copy can't update itself.
pub fn unsupported_message(why: Unsupported) -> &'static str {
    match why {
        Unsupported::Sandboxed => {
            "This copy of Ferric runs in a Flatpak or Snap sandbox, which updates it. Update it from your app store, or download the new version."
        }
        Unsupported::OtherPackageManager => {
            "This copy of Ferric wasn't installed from our .deb, .rpm or AppImage (for example the Arch/AUR package or a build from source), so it can't update itself. Update it the way you installed it (for example paru -Syu), or download the new version."
        }
        Unsupported::NoPasswordPrompt => {
            "Updating a package needs pkexec (polkit) to ask for your password, and it isn't installed. Install polkit, or download the new version."
        }
    }
}

/// Shown when a release has no file for this kind of install.
pub const NO_FILE_MESSAGE: &str =
    "This release has no download that Ferric can install for this copy yet. Download the new version from the release page.";

/// Whether a release file is the kind this install can use. Guards against
/// installing the wrong format when a release lists no file for our kind (the
/// updater falls back to the AppImage entry).
pub fn artifact_fits(kind: InstallKind, url_path: &str) -> bool {
    let path = url_path.to_ascii_lowercase();
    match kind {
        InstallKind::Deb => path.ends_with(".deb"),
        InstallKind::Rpm => path.ends_with(".rpm"),
        InstallKind::InPlace => !path.ends_with(".deb") && !path.ends_with(".rpm"),
        InstallKind::Unsupported(_) => false,
    }
}

/// `/proc/self/exe` gains this suffix when the file was replaced while running.
pub fn strip_deleted(path: &str) -> &str {
    path.strip_suffix(" (deleted)").unwrap_or(path)
}

/// Everything the background updater looks at once a minute.
#[derive(Debug, Clone, Copy)]
pub struct Facts {
    /// Settings → "Install updates automatically".
    pub auto: bool,
    pub kind: InstallKind,
    /// The release file for this install was found and fits it.
    pub fits: bool,
    /// The update is downloaded and verified, waiting in memory.
    pub downloaded: bool,
    pub game_running: bool,
    /// A game download or an upload is in progress.
    pub transfers: bool,
    /// The user is looking at the window.
    pub window_focused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing to do (automatic updates off, or not possible here).
    Nothing,
    /// Fetch the update in the background.
    Download,
    /// Downloaded, but not a good moment to restart; look again soon.
    Wait,
    /// Downloaded; installing asks for a password, so only tell the user.
    TellReady,
    /// Install it now and restart.
    InstallNow,
}

pub fn next_step(f: &Facts) -> Step {
    if !f.auto || !f.kind.can_install() || !f.fits {
        return Step::Nothing;
    }
    if !f.downloaded {
        return Step::Download;
    }
    if f.kind.needs_password() {
        return Step::TellReady;
    }
    if f.game_running || f.transfers || f.window_focused {
        return Step::Wait;
    }
    Step::InstallNow
}

/// Installing while quitting: only where it needs no password and no game is
/// running. Downloads and uploads are stopped by then anyway.
pub fn install_on_quit(f: &Facts) -> bool {
    f.auto
        && f.kind.can_install()
        && !f.kind.needs_password()
        && f.fits
        && f.downloaded
        && !f.game_running
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linux() -> Probe {
        Probe {
            linux: true,
            appimage: false,
            sandboxed: false,
            bundle: Bundle::Deb,
            owned_by_dpkg: true,
            owned_by_rpm: false,
            has_pkexec: true,
        }
    }

    #[test]
    fn windows_and_mac_update_in_place() {
        let p = Probe {
            linux: false,
            bundle: Bundle::Other,
            ..linux()
        };
        assert_eq!(classify(&p), InstallKind::InPlace);
    }

    #[test]
    fn appimage_updates_in_place() {
        let p = Probe {
            appimage: true,
            bundle: Bundle::Other,
            ..linux()
        };
        assert_eq!(classify(&p), InstallKind::InPlace);
    }

    #[test]
    fn deb_install_updates_through_dpkg() {
        assert_eq!(classify(&linux()), InstallKind::Deb);
        assert!(InstallKind::Deb.needs_password());
    }

    #[test]
    fn rpm_install_updates_through_rpm() {
        let p = Probe {
            bundle: Bundle::Rpm,
            owned_by_dpkg: false,
            owned_by_rpm: true,
            ..linux()
        };
        assert_eq!(classify(&p), InstallKind::Rpm);
    }

    #[test]
    fn deb_binary_unpacked_on_arch_is_not_ours_to_update() {
        // The AUR package extracts the .deb: stamped "deb", but dpkg has no
        // record of the file.
        let p = Probe {
            owned_by_dpkg: false,
            ..linux()
        };
        assert_eq!(
            classify(&p),
            InstallKind::Unsupported(Unsupported::OtherPackageManager)
        );
    }

    #[test]
    fn a_deb_does_not_count_as_an_rpm_install() {
        let p = Probe {
            bundle: Bundle::Rpm,
            owned_by_dpkg: true,
            owned_by_rpm: false,
            ..linux()
        };
        assert_eq!(
            classify(&p),
            InstallKind::Unsupported(Unsupported::OtherPackageManager)
        );
    }

    #[test]
    fn source_builds_are_not_updated() {
        let p = Probe {
            bundle: Bundle::Other,
            owned_by_dpkg: false,
            ..linux()
        };
        assert_eq!(
            classify(&p),
            InstallKind::Unsupported(Unsupported::OtherPackageManager)
        );
    }

    #[test]
    fn sandboxes_are_not_updated() {
        let p = Probe {
            sandboxed: true,
            ..linux()
        };
        assert_eq!(
            classify(&p),
            InstallKind::Unsupported(Unsupported::Sandboxed)
        );
    }

    #[test]
    fn packages_need_a_way_to_ask_for_the_password() {
        let p = Probe {
            has_pkexec: false,
            ..linux()
        };
        assert_eq!(
            classify(&p),
            InstallKind::Unsupported(Unsupported::NoPasswordPrompt)
        );
    }

    #[test]
    fn every_refusal_offers_the_download() {
        for why in [
            Unsupported::Sandboxed,
            Unsupported::OtherPackageManager,
            Unsupported::NoPasswordPrompt,
        ] {
            assert!(unsupported_message(why).contains("download"));
        }
    }

    #[test]
    fn release_file_must_match_the_install() {
        let deb = "/r/download/v1/Ferric_1.0.0_amd64.deb";
        let rpm = "/r/download/v1/Ferric-1.0.0-1.x86_64.rpm";
        let app = "/r/download/v1/Ferric_1.0.0_amd64.AppImage";
        let exe = "/r/download/v1/Ferric_1.0.0_x64-setup.exe";
        assert!(artifact_fits(InstallKind::Deb, deb));
        assert!(!artifact_fits(InstallKind::Deb, app));
        assert!(artifact_fits(InstallKind::Rpm, rpm));
        assert!(!artifact_fits(InstallKind::Rpm, deb));
        assert!(artifact_fits(InstallKind::InPlace, app));
        assert!(artifact_fits(InstallKind::InPlace, exe));
        assert!(!artifact_fits(InstallKind::InPlace, deb));
        assert!(!artifact_fits(
            InstallKind::Unsupported(Unsupported::Sandboxed),
            app
        ));
    }

    #[test]
    fn replaced_executables_lose_the_deleted_suffix() {
        assert_eq!(
            strip_deleted("/usr/bin/ferric-desktop (deleted)"),
            "/usr/bin/ferric-desktop"
        );
        assert_eq!(
            strip_deleted("/usr/bin/ferric-desktop"),
            "/usr/bin/ferric-desktop"
        );
    }

    fn facts() -> Facts {
        Facts {
            auto: true,
            kind: InstallKind::InPlace,
            fits: true,
            downloaded: true,
            game_running: false,
            transfers: false,
            window_focused: false,
        }
    }

    #[test]
    fn nothing_happens_when_automatic_updates_are_off() {
        let f = Facts {
            auto: false,
            downloaded: false,
            ..facts()
        };
        assert_eq!(next_step(&f), Step::Nothing);
    }

    #[test]
    fn nothing_happens_where_updating_is_not_possible() {
        let f = Facts {
            kind: InstallKind::Unsupported(Unsupported::OtherPackageManager),
            ..facts()
        };
        assert_eq!(next_step(&f), Step::Nothing);
        let f = Facts {
            fits: false,
            ..facts()
        };
        assert_eq!(next_step(&f), Step::Nothing);
    }

    #[test]
    fn downloads_first() {
        let f = Facts {
            downloaded: false,
            window_focused: true,
            game_running: true,
            ..facts()
        };
        assert_eq!(next_step(&f), Step::Download);
    }

    #[test]
    fn installs_when_idle_and_out_of_sight() {
        assert_eq!(next_step(&facts()), Step::InstallNow);
    }

    #[test]
    fn waits_for_games_transfers_and_the_user() {
        for f in [
            Facts {
                game_running: true,
                ..facts()
            },
            Facts {
                transfers: true,
                ..facts()
            },
            Facts {
                window_focused: true,
                ..facts()
            },
        ] {
            assert_eq!(next_step(&f), Step::Wait);
        }
    }

    #[test]
    fn packages_never_prompt_for_a_password_unasked() {
        for kind in [InstallKind::Deb, InstallKind::Rpm] {
            let f = Facts { kind, ..facts() };
            assert_eq!(next_step(&f), Step::TellReady);
            // Even when busy: it only tells.
            let f = Facts {
                kind,
                game_running: true,
                transfers: true,
                ..facts()
            };
            assert_eq!(next_step(&f), Step::TellReady);
        }
    }

    #[test]
    fn quitting_installs_only_without_a_password_and_without_a_game() {
        assert!(install_on_quit(&Facts {
            window_focused: true,
            transfers: true,
            ..facts()
        }));
        assert!(!install_on_quit(&Facts {
            game_running: true,
            ..facts()
        }));
        assert!(!install_on_quit(&Facts {
            kind: InstallKind::Deb,
            ..facts()
        }));
        assert!(!install_on_quit(&Facts {
            downloaded: false,
            ..facts()
        }));
        assert!(!install_on_quit(&Facts {
            auto: false,
            ..facts()
        }));
    }
}
