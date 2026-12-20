//! Looks up the newest published release. Nothing is downloaded or installed here.

use serde::Deserialize;
use std::process::{Command, Stdio};

/// "owner/name" of the GitHub project that publishes FilEx releases. Update checks stay
/// switched off while it is empty.
pub const REPOSITORY: &str = "IDLEGLANCE/FilEx";

#[derive(Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
}

#[derive(Deserialize)]
struct Latest {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

pub fn repository_url() -> Option<String> {
    (!REPOSITORY.is_empty()).then(|| format!("https://github.com/{REPOSITORY}"))
}

fn parts(version: &str) -> Vec<u64> {
    version
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .map_while(|part| part.parse().ok())
        .collect()
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (candidate, current) = (parts(candidate), parts(current));
    !candidate.is_empty() && candidate > current
}

fn parse(body: &[u8], current: &str) -> Result<Option<Release>, String> {
    let latest: Latest =
        serde_json::from_slice(body).map_err(|_| "The update server sent an unexpected answer.")?;
    if latest.draft || latest.prerelease || !is_newer(&latest.tag_name, current) {
        return Ok(None);
    }
    // Only ever open the project's own pages.
    if !latest.html_url.starts_with("https://github.com/") {
        return Err("The update server sent an unexpected link.".into());
    }
    Ok(Some(Release {
        version: latest.tag_name.trim_start_matches(['v', 'V']).to_owned(),
        url: latest.html_url,
    }))
}

/// `Ok(None)` means FilEx is up to date.
pub fn check(current: &str) -> Result<Option<Release>, String> {
    if REPOSITORY.is_empty() {
        return Err("No update source is configured yet.".into());
    }
    let mut command = Command::new(crate::compression_links::curl_path().map_err(|e| e.to_string())?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let output = command
        .args([
            "-q", "--silent", "--fail", "--location", "--max-redirs", "3", "--proto", "=https",
            "--max-time", "12", "--connect-timeout", "8", "--max-filesize", "1048576",
            "--header", "Accept: application/vnd.github+json", "--header", "User-Agent: FilEx",
        ])
        .arg("--url")
        .arg(format!("https://api.github.com/repos/{REPOSITORY}/releases/latest"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "Could not start the Windows downloader.")?;
    if !output.status.success() {
        return Err("Could not reach GitHub. Check your internet connection.".into());
    }
    parse(&output.stdout, current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.5"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("nightly", "0.1.0"));
    }

    #[test]
    fn newer_stable_releases_are_reported() {
        let body = br#"{"tag_name":"v0.3.0","html_url":"https://github.com/x/y/releases/tag/v0.3.0"}"#;
        assert_eq!(
            parse(body, "0.1.0").unwrap(),
            Some(Release { version: "0.3.0".into(), url: "https://github.com/x/y/releases/tag/v0.3.0".into() })
        );
        assert_eq!(parse(body, "0.3.0").unwrap(), None);
        let draft = br#"{"tag_name":"v9.0.0","html_url":"https://github.com/x/y","prerelease":true}"#;
        assert_eq!(parse(draft, "0.1.0").unwrap(), None);
        let foreign = br#"{"tag_name":"v9.0.0","html_url":"https://example.com/"}"#;
        assert!(parse(foreign, "0.1.0").is_err());
    }
}
