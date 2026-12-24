//! Removing private details from report text before it leaves the PC: the
//! home folder becomes `~`, the user name `<user>`, the host name `<host>`
//! (unless it is the device name the server already knows), and tokens,
//! keys and passwords in URLs `<redacted>`.

const REDACTED: &str = "<redacted>";

/// Keys whose values are secrets in `key=value` / `"key": "value"` text.
const SECRET_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "api_key",
    "apikey",
    "key",
    "secret",
    "password",
    "passwd",
    "sig",
    "signature",
    "x-amz-signature",
    "x-amz-credential",
];

#[derive(Debug, Clone, Default)]
pub struct Redactor {
    home: Option<String>,
    user: Option<String>,
    host: Option<String>,
}

impl Redactor {
    pub fn new(home: Option<String>, user: Option<String>, host: Option<String>) -> Self {
        let keep = |v: &Option<String>| -> Option<String> {
            v.as_deref()
                .map(str::trim)
                .filter(|v| v.len() >= 3)
                .map(str::to_string)
        };
        Self {
            home: home
                .map(|h| h.trim_end_matches('/').to_string())
                .filter(|h| h.len() > 1),
            user: keep(&user),
            host: keep(&host),
        }
    }

    /// This PC's details. The host name is kept when it is the device name.
    pub fn for_this_pc(device_name: &str) -> Self {
        let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned());
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .or_else(|_| std::env::var("USERNAME"))
            .ok()
            .or_else(|| {
                dirs::home_dir()
                    .and_then(|h| h.file_name().map(|n| n.to_string_lossy().into_owned()))
            });
        let host = std::fs::read_to_string("/etc/hostname")
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok())
            .or_else(|| std::env::var("COMPUTERNAME").ok())
            .map(|h| h.trim().to_string())
            .filter(|h| !h.eq_ignore_ascii_case(device_name.trim()));
        Self::new(home, user, host)
    }

    pub fn apply(&self, text: &str) -> String {
        let mut out = text.to_string();
        if let Some(home) = &self.home {
            out = replace_folder(&out, home);
        }
        if let Some(user) = &self.user {
            // The same home folder as seen from elsewhere (Silverblue, macOS).
            for prefix in ["/var/home/", "/home/", "/Users/"] {
                out = replace_folder(&out, &format!("{prefix}{user}"));
            }
        }
        out = scrub_secrets(&out);
        if let Some(user) = &self.user {
            out = replace_word(&out, user, "<user>");
        }
        if let Some(host) = &self.host {
            out = replace_word(&out, host, "<host>");
        }
        out
    }
}

/// Replaces the folder `path` with `~` where it is a whole folder name
/// (`/home/sam/x` and `/home/sam`, not `/home/samuel`).
fn replace_folder(text: &str, path: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, _) in text.match_indices(path) {
        if at < last {
            continue;
        }
        let end = at + path.len();
        if text[..at].chars().next_back().is_some_and(is_key_char)
            || text[end..].chars().next().is_some_and(is_key_char)
        {
            continue;
        }
        out.push_str(&text[last..at]);
        out.push('~');
        last = end;
    }
    out.push_str(&text[last..]);
    out
}

/// Replaces `word` where it stands on its own (case-insensitive), not
/// inside a longer name.
fn replace_word(text: &str, word: &str, with: &str) -> String {
    let lower = text.to_lowercase();
    let needle = word.to_lowercase();
    if lower.len() != text.len() || needle.is_empty() {
        // Lowercasing changed byte offsets (rare scripts): exact matches only.
        return replace_word_exact(text, word, with);
    }
    let is_part = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, _) in lower.match_indices(&needle) {
        if at < last {
            continue;
        }
        let end = at + needle.len();
        if !text.is_char_boundary(at) || !text.is_char_boundary(end) {
            continue;
        }
        let before = text[..at].chars().next_back();
        let after = text[end..].chars().next();
        if before.is_some_and(is_part) || after.is_some_and(is_part) {
            continue;
        }
        out.push_str(&text[last..at]);
        out.push_str(with);
        last = end;
    }
    out.push_str(&text[last..]);
    out
}

fn replace_word_exact(text: &str, word: &str, with: &str) -> String {
    let is_part = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, _) in text.match_indices(word) {
        if at < last {
            continue;
        }
        let end = at + word.len();
        if text[..at].chars().next_back().is_some_and(is_part)
            || text[end..].chars().next().is_some_and(is_part)
        {
            continue;
        }
        out.push_str(&text[last..at]);
        out.push_str(with);
        last = end;
    }
    out.push_str(&text[last..]);
    out
}

/// Bearer tokens, `user:pass@` in URLs, `token=`-style values and long
/// random strings.
pub fn scrub_secrets(text: &str) -> String {
    let text = scrub_bearer(text);
    let text = scrub_url_credentials(&text);
    let text = scrub_assignments(&text);
    scrub_long_tokens(&text)
}

fn scrub_bearer(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let lower = line.to_ascii_lowercase();
        if let Some(at) = lower.find("authorization:") {
            out.push_str(&line[..at + "authorization:".len()]);
            out.push(' ');
            out.push_str(REDACTED);
            continue;
        }
        let mut rest = line;
        let mut rest_lower = lower.as_str();
        while let Some(at) = rest_lower.find("bearer ") {
            let start = at + "bearer ".len();
            out.push_str(&rest[..start]);
            let value_len = rest[start..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(rest.len() - start);
            if value_len > 0 {
                out.push_str(REDACTED);
            }
            rest = &rest[start + value_len..];
            rest_lower = &rest_lower[start + value_len..];
        }
        out.push_str(rest);
    }
    out
}

fn scrub_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let start = at + 3;
        out.push_str(&rest[..start]);
        let end = rest[start..]
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .map_or(rest.len(), |end| start + end);
        let authority = &rest[start..end];
        match authority.rfind('@') {
            Some(user_end) if user_end > 0 => {
                out.push_str(REDACTED);
                out.push_str(&authority[user_end..]);
            }
            _ => out.push_str(authority),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn scrub_assignments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if !is_key_char(c) || (index > 0 && is_key_char(chars[index - 1])) {
            out.push(c);
            index += 1;
            continue;
        }
        let mut end = index;
        while end < chars.len() && is_key_char(chars[end]) {
            end += 1;
        }
        let key: String = chars[index..end].iter().collect();
        out.push_str(&key);
        index = end;
        if !SECRET_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
            continue;
        }
        let mut probe = index;
        if probe < chars.len() && (chars[probe] == '"' || chars[probe] == '\'') {
            probe += 1;
        }
        while probe < chars.len() && chars[probe] == ' ' {
            probe += 1;
        }
        if probe >= chars.len() || !(chars[probe] == '=' || chars[probe] == ':') {
            continue;
        }
        probe += 1;
        while probe < chars.len() && chars[probe] == ' ' {
            probe += 1;
        }
        let quote = chars
            .get(probe)
            .copied()
            .filter(|q| *q == '"' || *q == '\'');
        if quote.is_some() {
            probe += 1;
        }
        let mut value_end = probe;
        while value_end < chars.len() {
            let v = chars[value_end];
            let stop = match quote {
                Some(q) => v == q || v == '\n',
                None => v.is_whitespace() || matches!(v, '&' | ',' | ';' | '"' | '\'' | ')'),
            };
            if stop {
                break;
            }
            value_end += 1;
        }
        out.extend(&chars[index..probe]);
        if value_end > probe {
            out.push_str(REDACTED);
        }
        index = value_end;
    }
    out
}

fn scrub_long_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let digits = word.chars().any(|c| c.is_ascii_digit());
        let letters = word.chars().any(|c| c.is_ascii_alphabetic());
        if word.len() >= 40 && digits && letters {
            out.push_str(REDACTED);
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in text.chars() {
        if is_key_char(c) {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}
