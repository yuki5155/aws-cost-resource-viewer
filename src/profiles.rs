//! AWS named profiles from the shared config / credentials files.

use std::path::PathBuf;

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn read(env_var: &str, default_name: &str) -> String {
    let path = std::env::var_os(env_var)
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".aws").join(default_name)));
    path.and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
}

/// Profile names found on this machine. `default` comes first when present.
pub fn list() -> Vec<String> {
    parse(
        &read("AWS_CONFIG_FILE", "config"),
        &read("AWS_SHARED_CREDENTIALS_FILE", "credentials"),
    )
}

/// `config` uses `[profile name]` (and `[default]`), `credentials` uses `[name]`.
/// `[sso-session ...]` and `[services ...]` sections are not profiles.
pub fn parse(config: &str, credentials: &str) -> Vec<String> {
    let mut names = Vec::new();
    let sections = |text: &str| -> Vec<String> {
        text.lines()
            .map(str::trim)
            .filter(|l| l.starts_with('[') && l.ends_with(']'))
            .map(|l| l[1..l.len() - 1].trim().to_string())
            .collect()
    };
    for s in sections(config) {
        if s == "default" {
            names.push(s);
        } else if let Some(name) = s.strip_prefix("profile ") {
            names.push(name.trim().to_string());
        }
    }
    names.extend(sections(credentials));
    names.sort();
    names.dedup();
    if let Some(i) = names.iter().position(|n| n == "default") {
        let d = names.remove(i);
        names.insert(0, d);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_config_and_credentials() {
        let config = "[default]\nregion = us-east-1\n\n[profile dev]\nregion = eu-west-1\n[sso-session corp]\nsso_region = us-east-1\n[services s3]\n";
        let credentials = "[default]\naws_access_key_id = x\n[ci]\naws_access_key_id = y\n";
        assert_eq!(parse(config, credentials), vec!["default", "ci", "dev"]);
    }

    #[test]
    fn empty_files() {
        assert!(parse("", "").is_empty());
    }
}
