//! Where a game's saves live on disk: save locations resolved from the
//! server's templates, and which files count as volatile.

use super::*;

/// One save location of the build's platform, resolved on this machine.
#[derive(Debug, Clone)]
pub(super) struct Location {
    /// Position among the game's save locations for this platform.
    pub(super) index: usize,
    pub(super) template: String,
    /// The template resolved here (wildcards and all).
    pub(super) resolved: PathBuf,
    /// The folder files are stored relative to.
    pub(super) base: PathBuf,
    pub(super) rule: Rule,
}

#[derive(Debug, Clone)]
pub(super) enum Rule {
    /// Everything under `base`. A missing `base` may also turn out to be a
    /// single file when restoring (see `prepare_restore`).
    All { name: String },
    /// Paths (relative to `base`) matching a wildcard pattern, and everything
    /// inside matching folders.
    Glob(GlobMatcher),
    /// `base/<name>`: the template names one file.
    File(String),
}

pub(super) fn has_wildcard(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

/// The game's save locations for `ctx.platform`. Unresolvable ones keep their
/// index but are skipped, as are ones too broad to sync safely (a whole home
/// folder or install folder).
pub(super) fn locations(game: &Game, ctx: &SaveContext) -> Vec<Location> {
    let windows = ctx.platform == "windows";
    saves::templates(game, &ctx.platform)
        .into_iter()
        .enumerate()
        .filter_map(|(index, path)| {
            let Some(resolved) = saves::resolve(&path, ctx) else {
                log::info!("save location {path:?} can't be resolved here; skipping it");
                return None;
            };
            let parts: Vec<Component> = resolved.components().collect();
            let wild = parts
                .iter()
                .position(|c| has_wildcard(&c.as_os_str().to_string_lossy()));
            let (base, rule) = match wild {
                Some(k) => {
                    let base: PathBuf = parts[..k].iter().collect();
                    let pattern = parts[k..]
                        .iter()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/");
                    let glob = GlobBuilder::new(&pattern)
                        .literal_separator(true)
                        .case_insensitive(windows)
                        .build();
                    match glob {
                        Ok(g) => (base, Rule::Glob(g.compile_matcher())),
                        Err(e) => {
                            log::warn!("skipping save location {path:?}: {e}");
                            return None;
                        }
                    }
                }
                None => {
                    let name = resolved.file_name()?.to_string_lossy().into_owned();
                    if resolved.is_file() {
                        (resolved.parent()?.to_path_buf(), Rule::File(name))
                    } else {
                        (resolved.clone(), Rule::All { name })
                    }
                }
            };
            if too_broad(&path, &base, &rule, ctx) {
                log::warn!("not syncing save location {path:?}: too broad");
                return None;
            }
            Some(Location {
                index,
                template: path.clone(),
                resolved,
                base,
                rule,
            })
        })
        .collect()
}

/// True when the location would take a whole folder like `{userprofile}`,
/// `{game}` or `/home`: syncing it would sweep up far more than saves, and a
/// restore would delete what isn't in the snapshot. A single file, or a
/// pattern with a literal part (`*.sav`), is fine anywhere.
pub(super) fn too_broad(template: &str, base: &Path, rule: &Rule, ctx: &SaveContext) -> bool {
    match rule {
        Rule::File(_) => return false,
        Rule::Glob(g) if g.glob().glob().contains(|c: char| !"*?/".contains(c)) => return false,
        _ => {}
    }
    if base.components().count() < 3 {
        return true;
    }
    let Some(end) = template.find('}').filter(|_| template.starts_with('{')) else {
        return false;
    };
    saves::resolve(&template[..=end], ctx).is_some_and(|root| base == root)
}

impl Location {
    /// Whether `rel` (relative to `base`, `/`-separated) belongs to this location.
    pub(super) fn includes(&self, rel: &str) -> bool {
        match &self.rule {
            Rule::All { .. } => true,
            Rule::File(name) => rel == name,
            // A matching folder includes everything in it.
            Rule::Glob(g) => {
                let mut prefix = String::new();
                rel.split('/').any(|part| {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(part);
                    g.is_match(&prefix)
                })
            }
        }
    }

    /// Whether `rel` is left out as volatile. A location naming one file
    /// always syncs it.
    pub(super) fn volatile(&self, rel: &str) -> bool {
        !matches!(self.rule, Rule::File(_)) && is_volatile(rel)
    }
}

/// Files that change on every launch without being saves: logs, crash
/// dumps, shader caches, engine analytics (Unity keeps `Unity/<id>/Analytics`
/// next to the saves in LocalLow).
pub(super) fn is_volatile(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let Some((name, dirs)) = parts.split_last() else {
        return false;
    };
    if name.ends_with(".log") || *name == "output_log.txt" || name.ends_with(".dmp") {
        return true;
    }
    if dirs
        .iter()
        .any(|d| matches!(*d, "crashes" | "crashdumps" | "shadercache" | "gpucache"))
    {
        return true;
    }
    dirs.iter()
        .position(|d| *d == "unity")
        .is_some_and(|u| dirs[u + 1..].contains(&"analytics"))
}

/// The resolved locations, as stored in `GameSync::synced_bases`.
pub(super) fn bases(locs: &[Location]) -> Vec<String> {
    locs.iter()
        .map(|l| format!("{}={}", l.index, l.resolved.display()))
        .collect()
}

/// For the log: where each location points and whether it exists.
pub(super) fn describe_locations(locs: &[Location]) -> String {
    locs.iter()
        .map(|l| {
            format!(
                "#{} {:?} -> {} ({})",
                l.index,
                l.template,
                l.resolved.display(),
                if l.base.is_dir() {
                    "folder exists"
                } else {
                    "folder missing"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}
