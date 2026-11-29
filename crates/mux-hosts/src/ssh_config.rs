//! Read-only `~/.ssh/config` parser with safe `Include` resolution.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::HostError;
use crate::registry::{HostEndpoint, HostEntry, HostSource, slugify_host_id};
use crate::ssh_compat::{validate_ssh_destination, validate_ssh_identity_file, validate_ssh_user};

const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_INCLUDED_FILES: usize = 64;

/// A concrete `Host` entry resolved from `~/.ssh/config`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SshConfigHost {
    /// Concrete alias from a `Host` directive (no `*`, `?`, or `!` patterns).
    pub alias: String,
    /// Resolved `HostName` (with `%h`/`%n` expanded), if specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    /// Resolved `User`, if specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Resolved `Port`, if specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// First resolved `IdentityFile` (with `~/` expanded), if specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<PathBuf>,
    /// Resolved `ProxyJump`, if specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_jump: Option<String>,
}

impl SshConfigHost {
    /// Convert this SSH config host into a [`HostEntry`] with [`HostSource::SshConfig`].
    #[must_use]
    pub fn to_host_entry(&self) -> HostEntry {
        let id = slugify_host_id(&self.alias).unwrap_or_else(|_| self.alias.to_ascii_lowercase());
        let mut extra_args = Vec::new();
        if let Some(ref jump) = self.proxy_jump
            && validate_proxy_jump(jump)
        {
            extra_args.push("-J".to_owned());
            extra_args.push(jump.clone());
        }

        HostEntry {
            id,
            label: self.alias.clone(),
            transport: HostEndpoint::Ssh {
                destination: self.alias.clone(),
                port: self.port,
                user: self.user.clone(),
                identity_file: self.identity_file.clone(),
                extra_args,
            },
            ink: None,
            source: HostSource::SshConfig,
            prefer_compat_ssh: false,
        }
    }
}

#[derive(Clone, Debug)]
struct HostBlock {
    patterns: Vec<String>,
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<PathBuf>,
    proxy_jump: Option<String>,
}

impl HostBlock {
    fn new(patterns: Vec<String>) -> Self {
        Self {
            patterns,
            hostname: None,
            user: None,
            port: None,
            identity_file: None,
            proxy_jump: None,
        }
    }

    fn matches(&self, alias: &str) -> bool {
        let mut matched_positive = false;
        for pattern in &self.patterns {
            if let Some(negated) = pattern.strip_prefix('!') {
                if glob_match(negated, alias) {
                    return false;
                }
            } else if glob_match(pattern, alias) {
                matched_positive = true;
            }
        }
        matched_positive
    }
}

struct ParseState<'a> {
    ssh_dir: &'a Path,
    home_dir: Option<&'a Path>,
    visited: HashSet<PathBuf>,
    files_read: usize,
    blocks: Vec<HostBlock>,
}

/// Read and parse the current user's `~/.ssh/config`.
///
/// Returns an empty list if no home directory or `~/.ssh/config` exists or it
/// cannot be read.
#[must_use]
pub fn read_default_ssh_config() -> Vec<SshConfigHost> {
    let Some(base_dirs) = directories::BaseDirs::new() else {
        return Vec::new();
    };
    let home = base_dirs.home_dir();
    let config_path = home.join(".ssh").join("config");
    match parse_ssh_config_file_with_home(&config_path, home) {
        Ok(hosts) => hosts,
        Err(error) => {
            warn!(path = %config_path.display(), %error, "could not read ~/.ssh/config");
            Vec::new()
        }
    }
}

/// Parse an SSH config file (and safe `Include` files), resolving `~/` via the
/// current user's home directory.
pub fn parse_ssh_config_file(path: &Path) -> Result<Vec<SshConfigHost>, HostError> {
    let home = directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
    parse_ssh_config_file_inner(path, home.as_deref())
}

/// Parse an SSH config file (and safe `Include` files) using an explicit `home_dir`
/// for `~/` expansion.
pub fn parse_ssh_config_file_with_home(
    path: &Path,
    home_dir: &Path,
) -> Result<Vec<SshConfigHost>, HostError> {
    parse_ssh_config_file_inner(path, Some(home_dir))
}

fn parse_ssh_config_file_inner(
    path: &Path,
    home_dir: Option<&Path>,
) -> Result<Vec<SshConfigHost>, HostError> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let ssh_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut state = ParseState {
        ssh_dir,
        home_dir,
        visited: HashSet::new(),
        files_read: 0,
        blocks: Vec::new(),
    };
    load_config_file(path, 0, &mut state)?;
    Ok(resolve_concrete_hosts(&state.blocks))
}

/// Parse SSH config text directly without reading `Include` files from disk.
#[must_use]
pub fn parse_ssh_config_str(content: &str) -> Vec<SshConfigHost> {
    let mut blocks = Vec::new();
    parse_lines_into_blocks(content, None, &mut blocks, &mut |_insert_at, _patterns| {});
    resolve_concrete_hosts(&blocks)
}

fn load_config_file(
    path: &Path,
    depth: usize,
    state: &mut ParseState<'_>,
) -> Result<(), HostError> {
    if depth > MAX_INCLUDE_DEPTH || state.files_read >= MAX_INCLUDED_FILES {
        warn!(path = %path.display(), depth, "stopping SSH config include expansion at safety limit");
        return Ok(());
    }

    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !state.visited.insert(canonical.clone()) {
        // Prevent include cycles.
        return Ok(());
    }

    let content = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) if depth > 0 => {
            warn!(path = %path.display(), %error, "skipping unreadable included SSH config");
            return Ok(());
        }
        Err(error) => return Err(HostError::io(path, error)),
    };
    state.files_read += 1;

    let mut include_queue: Vec<(usize, Vec<String>)> = Vec::new();
    let home_dir = state.home_dir;
    parse_lines_into_blocks(
        &content,
        home_dir,
        &mut state.blocks,
        &mut |insert_at, patterns| {
            include_queue.push((insert_at, patterns));
        },
    );

    // Process includes in order. We insert included blocks at their exact lexical
    // position so OpenSSH first-match-wins ordering is preserved.
    let mut offset = 0_usize;
    for (insert_at, patterns) in include_queue {
        let matched_paths = resolve_include_patterns(&patterns, state.ssh_dir, state.home_dir);
        for included_path in matched_paths {
            let mut sub_state = ParseState {
                ssh_dir: state.ssh_dir,
                home_dir: state.home_dir,
                visited: state.visited.clone(),
                files_read: state.files_read,
                blocks: Vec::new(),
            };
            let _ = load_config_file(&included_path, depth + 1, &mut sub_state);
            state.visited = sub_state.visited;
            state.files_read = sub_state.files_read;
            let added = sub_state.blocks.len();
            let pos = (insert_at + offset).min(state.blocks.len());
            state.blocks.splice(pos..pos, sub_state.blocks);
            offset += added;
        }
    }

    state.visited.remove(&canonical);
    Ok(())
}

fn parse_lines_into_blocks(
    content: &str,
    home_dir: Option<&Path>,
    blocks: &mut Vec<HostBlock>,
    on_include: &mut impl FnMut(usize, Vec<String>),
) {
    let mut active_block: Option<usize> = None;
    let mut in_match_block = false;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((keyword, value)) = split_directive(trimmed) else {
            continue;
        };

        match keyword.to_ascii_lowercase().as_str() {
            "host" => {
                in_match_block = false;
                let patterns = split_ssh_tokens(value);
                if patterns.is_empty() {
                    active_block = None;
                } else {
                    blocks.push(HostBlock::new(patterns));
                    active_block = Some(blocks.len() - 1);
                }
            }
            "match" => {
                // Do not leak `Match` directives into the preceding `Host` block.
                in_match_block = true;
                active_block = None;
            }
            "include" => {
                let patterns = split_ssh_tokens(value);
                if !patterns.is_empty() {
                    on_include(blocks.len(), patterns);
                }
            }
            other => {
                if in_match_block {
                    continue;
                }
                let index = active_block.unwrap_or_else(|| {
                    // Top-level directives before any `Host` apply to all hosts.
                    blocks.push(HostBlock::new(vec!["*".to_owned()]));
                    let idx = blocks.len() - 1;
                    active_block = Some(idx);
                    idx
                });
                apply_directive(&mut blocks[index], other, value, home_dir);
            }
        }
    }
}

fn apply_directive(
    block: &mut HostBlock,
    keyword_lower: &str,
    raw_value: &str,
    home_dir: Option<&Path>,
) {
    let value = unquote_single_value(raw_value);
    if value.is_empty() {
        return;
    }

    match keyword_lower {
        "hostname" if block.hostname.is_none() => {
            block.hostname = Some(value);
        }
        "user" if block.user.is_none() => {
            if validate_ssh_user(&value).is_ok() {
                block.user = Some(value);
            }
        }
        "port" if block.port.is_none() => {
            if let Ok(port) = value.parse::<u16>()
                && port > 0
            {
                block.port = Some(port);
            }
        }
        "identityfile" if block.identity_file.is_none() => {
            let expanded = expand_tilde_path(&value, home_dir);
            if validate_ssh_identity_file(&expanded).is_ok() {
                block.identity_file = Some(expanded);
            }
        }
        "proxyjump"
            if block.proxy_jump.is_none()
                && !value.eq_ignore_ascii_case("none")
                && validate_proxy_jump(&value) =>
        {
            block.proxy_jump = Some(value);
        }
        _ => {}
    }
}

fn resolve_concrete_hosts(blocks: &[HostBlock]) -> Vec<SshConfigHost> {
    let mut seen_aliases = HashSet::new();
    let mut concrete_aliases = Vec::new();

    for block in blocks {
        for pattern in &block.patterns {
            if is_concrete_alias(pattern)
                && validate_ssh_destination(pattern).is_ok()
                && seen_aliases.insert(pattern.to_ascii_lowercase())
            {
                concrete_aliases.push(pattern.clone());
            }
        }
    }

    concrete_aliases
        .into_iter()
        .map(|alias| resolve_single_host(&alias, blocks))
        .collect()
}

fn resolve_single_host(alias: &str, blocks: &[HostBlock]) -> SshConfigHost {
    let mut hostname: Option<String> = None;
    let mut user: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut identity_file: Option<PathBuf> = None;
    let mut proxy_jump: Option<String> = None;

    for block in blocks {
        if !block.matches(alias) {
            continue;
        }
        if hostname.is_none()
            && let Some(ref raw_hostname) = block.hostname
        {
            let expanded = expand_hostname_tokens(raw_hostname, alias);
            if validate_ssh_destination(&expanded).is_ok() {
                hostname = Some(expanded);
            }
        }
        if user.is_none() {
            user.clone_from(&block.user);
        }
        if port.is_none() {
            port = block.port;
        }
        if identity_file.is_none() {
            identity_file.clone_from(&block.identity_file);
        }
        if proxy_jump.is_none() {
            proxy_jump.clone_from(&block.proxy_jump);
        }
    }

    SshConfigHost {
        alias: alias.to_owned(),
        hostname,
        user,
        port,
        identity_file,
        proxy_jump,
    }
}

fn is_concrete_alias(pattern: &str) -> bool {
    !pattern.is_empty()
        && !pattern.starts_with('!')
        && !pattern.starts_with('-')
        && !pattern.contains(['*', '?', '@'])
}

fn validate_proxy_jump(value: &str) -> bool {
    if value.is_empty()
        || value.chars().any(char::is_control)
        || value.chars().any(char::is_whitespace)
    {
        return false;
    }
    value
        .split(',')
        .all(|hop| !hop.is_empty() && !hop.starts_with('-'))
}

fn expand_hostname_tokens(raw: &str, alias: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.peek().copied() {
                Some('h' | 'n') => {
                    chars.next();
                    out.push_str(alias);
                }
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                _ => out.push('%'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn expand_tilde_path(raw: &str, home_dir: Option<&Path>) -> PathBuf {
    if raw == "~"
        && let Some(home) = home_dir
    {
        return home.to_path_buf();
    }
    if let Some(relative) = raw.strip_prefix("~/")
        && let Some(home) = home_dir
    {
        return home.join(relative);
    }
    PathBuf::from(raw)
}

fn split_directive(line: &str) -> Option<(&str, &str)> {
    let split_index = line.find(|ch: char| ch.is_whitespace() || ch == '=')?;
    let keyword = &line[..split_index];
    let rest = line[split_index..].trim_start();
    let value = rest.strip_prefix('=').map_or(rest, str::trim_start);
    if keyword.is_empty() || value.is_empty() {
        return None;
    }
    Some((keyword, value))
}

fn split_ssh_tokens(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in value.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn unquote_single_value(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn resolve_include_patterns(
    patterns: &[String],
    ssh_dir: &Path,
    home_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut results = Vec::new();
    for pattern in patterns {
        let expanded = expand_tilde_path(pattern, home_dir);
        let full = if expanded.is_absolute() {
            expanded
        } else {
            ssh_dir.join(expanded)
        };
        expand_simple_glob(&full, &mut results);
    }
    results
}

fn expand_simple_glob(path: &Path, out: &mut Vec<PathBuf>) {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if !file_name.contains(['*', '?']) {
        if path.is_file() {
            out.push(path.to_path_buf());
        }
        return;
    }

    let Some(parent) = path.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let mut matched: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let entry_path = entry.path();
            if !entry_path.is_file() {
                return None;
            }
            let name = entry.file_name();
            let name_str = name.to_str()?;
            glob_match(file_name, name_str).then_some(entry_path)
        })
        .collect();
    matched.sort();
    out.extend(matched);
}

/// Iterative `*` and `?` wildcard matcher (case-sensitive, linear worst-case in practice).
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0_usize, 0_usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0_usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_concrete_hosts_and_applies_first_match_wildcard_defaults() {
        let config = r#"
# Comment line
Host prod-web prod-api
    HostName %h.internal.example.com
    User deploy
    ProxyJump bastion.example.com

Host prod-* !prod-api
    Port 2222
    IdentityFile "~/.ssh/prod_ed25519"

Match host prod-web exec "test -f /tmp/foo"
    User overridden-in-match-should-be-ignored

Host devbox
    HostName=10.0.0.42
    Port = 2200

Host *
    User fallback
    Port 22
    IdentityFile ~/.ssh/id_ed25519
    ProxyJump none
"#;

        let hosts = parse_ssh_config_str(config);
        assert_eq!(hosts.len(), 3);

        assert_eq!(hosts[0].alias, "prod-web");
        assert_eq!(
            hosts[0].hostname.as_deref(),
            Some("prod-web.internal.example.com")
        );
        assert_eq!(hosts[0].user.as_deref(), Some("deploy"));
        assert_eq!(hosts[0].port, Some(2222));
        assert_eq!(
            hosts[0].identity_file,
            Some(PathBuf::from("~/.ssh/prod_ed25519"))
        );
        assert_eq!(hosts[0].proxy_jump.as_deref(), Some("bastion.example.com"));

        // `prod-api` was negated in `Host prod-* !prod-api`, so it falls through to `Host *`.
        assert_eq!(hosts[1].alias, "prod-api");
        assert_eq!(
            hosts[1].hostname.as_deref(),
            Some("prod-api.internal.example.com")
        );
        assert_eq!(hosts[1].user.as_deref(), Some("deploy"));
        assert_eq!(hosts[1].port, Some(22));
        assert_eq!(
            hosts[1].identity_file,
            Some(PathBuf::from("~/.ssh/id_ed25519"))
        );

        assert_eq!(hosts[2].alias, "devbox");
        assert_eq!(hosts[2].hostname.as_deref(), Some("10.0.0.42"));
        assert_eq!(hosts[2].user.as_deref(), Some("fallback"));
        assert_eq!(hosts[2].port, Some(2200));
        assert_eq!(hosts[2].proxy_jump, None);
    }

    #[test]
    fn resolves_includes_expands_tilde_and_blocks_include_loops() {
        let temp = tempfile::tempdir().expect("temp home");
        let ssh_dir = temp.path().join(".ssh");
        let conf_d = ssh_dir.join("config.d");
        fs::create_dir_all(&conf_d).expect("create config.d");

        fs::write(
            ssh_dir.join("config"),
            r"
Include config.d/*.conf
Include missing.conf

Host main-box
    HostName 192.168.1.10
    IdentityFile ~/.ssh/main_key
",
        )
        .expect("write root config");

        // Intentional cycle back to root config!
        fs::write(
            conf_d.join("01-loop.conf"),
            r"
Include ../config

Host lab-gpu
    HostName 100.64.0.99
    User ml
    Port 2222
    IdentityFile ~/.ssh/lab_key
",
        )
        .expect("write included config");

        let hosts =
            parse_ssh_config_file_with_home(&ssh_dir.join("config"), temp.path()).expect("parse");
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].alias, "lab-gpu");
        assert_eq!(
            hosts[0].identity_file,
            Some(temp.path().join(".ssh/lab_key"))
        );
        assert_eq!(hosts[1].alias, "main-box");
        assert_eq!(
            hosts[1].identity_file,
            Some(temp.path().join(".ssh/main_key"))
        );
    }

    #[test]
    fn skips_dangerous_leading_dash_and_at_sign_aliases() {
        let config = r"
Host -oProxyCommand=id
    HostName evil.example.com

Host alice@ambiguous-box
    HostName ambiguous.example.com

Host safe-box
    HostName safe.example.com

Host *
    User defaultuser
";
        let hosts = parse_ssh_config_str(config);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].alias, "safe-box");
        assert!(hosts[0].to_host_entry().validate().is_ok());
    }
}
