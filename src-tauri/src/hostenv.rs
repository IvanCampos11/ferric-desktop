//! A clean environment for games when Ferric runs as an AppImage.
//!
//! The AppImage's start script points library, GTK/GIO, GStreamer, Python and
//! data search paths into the mounted image (`$APPDIR`), and forces
//! `GDK_BACKEND=x11` for the webview. Child processes inherit all of that, so
//! games, Proton, umu-launcher and Wine end up loading Ferric's bundled
//! libraries instead of the system's and fail to start. Before launching
//! anything we drop or trim every variable that points into the image, so the
//! game sees the same environment as with the native package.
//! Outside an AppImage this does nothing.

use std::ffi::{OsStr, OsString};
use std::path::Path;

/// Set by the AppImage runtime / AppRun; meaningless to child processes.
const APPIMAGE_ONLY: &[&str] = &["APPDIR", "APPIMAGE", "ARGV0", "OWD"];
/// Forced by the AppImage's GTK hook for the webview, not chosen by the user.
const FORCED_BY_APPRUN: &[&str] = &["GDK_BACKEND"];

#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Remove(OsString),
    Set(OsString, OsString),
}

/// What to change in `vars` so nothing points into `appdir`.
pub fn changes<I>(vars: I, appdir: &Path) -> Vec<Change>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let mut out = Vec::new();
    for (key, value) in vars {
        let name = key.to_string_lossy();
        if APPIMAGE_ONLY.contains(&name.as_ref()) || FORCED_BY_APPRUN.contains(&name.as_ref()) {
            out.push(Change::Remove(key));
            continue;
        }
        if !points_into(&value, appdir) {
            continue;
        }
        // A search path: keep the host's entries, drop the image's.
        let kept: Vec<_> = std::env::split_paths(&value)
            .filter(|p| !p.as_os_str().is_empty() && !p.starts_with(appdir))
            .collect();
        match std::env::join_paths(&kept) {
            Ok(joined) if !kept.is_empty() => out.push(Change::Set(key, joined)),
            _ => out.push(Change::Remove(key)),
        }
    }
    out
}

fn points_into(value: &OsStr, appdir: &Path) -> bool {
    let appdir = appdir.as_os_str().to_string_lossy();
    !appdir.is_empty() && value.to_string_lossy().contains(appdir.as_ref())
}

/// Applies [`changes`] for the current process environment to `cmd`.
pub fn apply(cmd: &mut tokio::process::Command) {
    let Some(appdir) = std::env::var_os("APPDIR") else {
        return;
    };
    if std::env::var_os("APPIMAGE").is_none() || appdir.is_empty() {
        return;
    }
    for change in changes(std::env::vars_os(), Path::new(&appdir)) {
        match change {
            Change::Remove(k) => {
                cmd.env_remove(k);
            }
            Change::Set(k, v) => {
                cmd.env(k, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(k: &str, val: &str) -> (OsString, OsString) {
        (k.into(), val.into())
    }

    #[test]
    fn trims_search_paths_and_drops_image_only_vars() {
        let appdir = Path::new("/tmp/.mount_FerricAbc");
        let got = changes(
            vec![
                v(
                    "PATH",
                    "/tmp/.mount_FerricAbc/usr/bin:/usr/local/bin:/usr/bin",
                ),
                v("LD_LIBRARY_PATH", "/tmp/.mount_FerricAbc/usr/lib"),
                v(
                    "XDG_DATA_DIRS",
                    "/tmp/.mount_FerricAbc/usr/share:/usr/share",
                ),
                v(
                    "GDK_PIXBUF_MODULE_FILE",
                    "/tmp/.mount_FerricAbc/usr/lib/loaders.cache",
                ),
                v("APPDIR", "/tmp/.mount_FerricAbc"),
                v("APPIMAGE", "/home/me/Ferric.AppImage"),
                v("GDK_BACKEND", "x11"),
                v("HOME", "/home/me"),
                v("WINEPREFIX", "/home/me/pfx"),
            ],
            appdir,
        );
        assert_eq!(
            got,
            vec![
                Change::Set("PATH".into(), "/usr/local/bin:/usr/bin".into()),
                Change::Remove("LD_LIBRARY_PATH".into()),
                Change::Set("XDG_DATA_DIRS".into(), "/usr/share".into()),
                Change::Remove("GDK_PIXBUF_MODULE_FILE".into()),
                Change::Remove("APPDIR".into()),
                Change::Remove("APPIMAGE".into()),
                Change::Remove("GDK_BACKEND".into()),
            ]
        );
    }

    #[test]
    fn leaves_everything_else_alone() {
        let got = changes(
            vec![v("PATH", "/usr/bin"), v("LANG", "en_US.UTF-8")],
            Path::new("/tmp/.mount_x"),
        );
        assert!(got.is_empty());
    }
}
