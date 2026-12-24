//! Known causes: a small table of log text → plain-language fix, shown to
//! the player right away and sent along so the server groups by cause.
//!
//! Rules are checked in order against the end of the game's log and Ferric's
//! own error message; the first match wins. Keep each one specific enough
//! that it doesn't fire on unrelated logs.

/// A matched rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hint {
    /// Stable id, sent to the server (lowercase, `-`).
    pub id: &'static str,
    /// What the player should do, in one or two sentences.
    pub summary: &'static str,
}

struct Rule {
    hint: Hint,
    /// Gets the lowercased text.
    matches: fn(&str) -> bool,
}

fn any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| text.contains(n))
}

const RULES: &[Rule] = &[
    Rule {
        hint: Hint {
            id: "umu-python-mismatch",
            summary: "Your system's umu-launcher and Python packages are out of sync, usually after a partial system update. Run a full system update, then try again.",
        },
        // umu-run is a Python program: an import that fails means the
        // system's Python modules don't match the libraries they load.
        matches: |t| {
            any(t, &["umu", "python"])
                && (any(t, &["importerror", "modulenotfounderror"])
                    || (t.contains("undefined symbol") && t.contains("python")))
        },
    },
    Rule {
        hint: Hint {
            id: "missing-vulkan",
            summary: "Vulkan isn't working on this PC. Install the Vulkan driver for your graphics card, including the 32-bit version, then try again.",
        },
        matches: |t| {
            any(
                t,
                &[
                    "vk_error_incompatible_driver",
                    "vk_error_initialization_failed",
                    "vkcreateinstance failed",
                    "failed to create vulkan instance",
                    "libvulkan.so.1: cannot open",
                    "vulkan-1.dll not found",
                    "dxvk: no adapters found",
                    "required vulkan extension",
                    "could not initialize vulkan",
                ],
            )
        },
    },
    Rule {
        hint: Hint {
            id: "missing-runner",
            summary: "No way to run Windows games was found. Install umu-launcher or Proton (for example through Steam or ProtonUp-Qt), or pick another tool in Settings or on the game page.",
        },
        matches: |t| {
            any(
                t,
                &[
                    "no way to run it was found",
                    "isn't installed anymore. pick another one",
                    "umu-run: not found",
                    "umu-run: command not found",
                    "wine: not found",
                    "wine: command not found",
                ],
            )
        },
    },
    Rule {
        hint: Hint {
            id: "out-of-disk",
            summary: "The disk is full. Free up some space, then try again.",
        },
        matches: |t| any(t, &["no space left on device", "os error 28", "enospc", "disk is full"]),
    },
    Rule {
        hint: Hint {
            id: "permission-denied",
            summary: "A file couldn't be opened or run: permission denied. Check that the install folder belongs to you and that its drive isn't mounted with noexec.",
        },
        matches: |t| any(t, &["permission denied", "os error 13", "eacces"]),
    },
    Rule {
        hint: Hint {
            id: "missing-library",
            summary: "A system library the game needs is missing. The log names it; install it with your package manager (older games often need the 32-bit version).",
        },
        matches: |t| t.contains("error while loading shared libraries"),
    },
    Rule {
        hint: Hint {
            id: "library-mismatch",
            summary: "A system library doesn't match what the game expects, often after a partial system update. Run a full system update, then try again.",
        },
        matches: |t| t.contains("undefined symbol") || t.contains("version `glibc_"),
    },
    Rule {
        hint: Hint {
            id: "missing-game-file",
            summary: "A game file is missing. Use \"Verify files\" on the game page, then try again.",
        },
        matches: |t| t.contains("is missing from the install folder"),
    },
];

/// The first rule matching `text` (game log tail and error message).
pub fn find(text: &str) -> Option<Hint> {
    let lower = text.to_lowercase();
    RULES
        .iter()
        .find(|rule| (rule.matches)(&lower))
        .map(|rule| rule.hint)
}

/// The line that best names the error: the last one that looks like an
/// error, skipping traceback frames. At most 300 characters.
pub fn error_line(log: &str) -> Option<String> {
    const WORDS: &[&str] = &[
        "error",
        "exception",
        "fatal",
        "segmentation fault",
        "undefined symbol",
        "not found",
        "failed",
        "cannot",
        "couldn't",
        "panicked",
        "denied",
        "no space left",
    ];
    log.lines()
        .rev()
        .take(400)
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("File \""))
        .find(|line| {
            let lower = line.to_lowercase();
            WORDS.iter().any(|w| lower.contains(w))
        })
        .map(|line| line.chars().take(300).collect())
}
