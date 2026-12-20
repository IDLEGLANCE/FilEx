//! Looks up the newest published release and installs it: the setup is downloaded from the
//! project's own GitHub release, checked against the checksum GitHub reports, then started.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const SETUP_NAME: &str = "FilEx-Setup.exe";
const MAX_SETUP_BYTES: u64 = 400_000_000;

/// "owner/name" of the GitHub project that publishes FilEx releases. Update checks stay
/// switched off while it is empty.
pub const REPOSITORY: &str = "IDLEGLANCE/FilEx";

#[derive(Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub notes: String,
    /// The setup file, when the release has one with a checksum; without it the release page opens.
    pub asset: Option<Asset>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Deserialize)]
struct AssetInfo {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Deserialize)]
struct Latest {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<AssetInfo>,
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
        notes: short_notes(latest.body.as_deref().unwrap_or_default()),
        asset: pick_asset(&latest.assets),
    }))
}

/// The setup of this project's release, or nothing if it is missing, foreign or without checksum.
fn pick_asset(assets: &[AssetInfo]) -> Option<Asset> {
    let prefix = format!("https://github.com/{REPOSITORY}/releases/download/");
    let asset = assets.iter().find(|asset| asset.name == SETUP_NAME)?;
    let sha256 = asset.digest.as_deref()?.strip_prefix("sha256:")?.to_ascii_lowercase();
    let valid = asset.browser_download_url.starts_with(&prefix)
        && (1..=MAX_SETUP_BYTES).contains(&asset.size)
        && sha256.len() == 64
        && sha256.bytes().all(|byte| byte.is_ascii_hexdigit());
    valid.then(|| Asset { url: asset.browser_download_url.clone(), size: asset.size, sha256 })
}

fn hidden(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
}

fn update_folder() -> PathBuf {
    std::env::temp_dir().join("FilEx-Update")
}

/// Removes a setup left behind by an earlier update.
pub fn clean_up() {
    let _ = std::fs::remove_dir_all(update_folder());
}

/// SHA-256 of a file in lower-case hex, computed with the Windows certutil tool.
fn sha256_of(path: &Path) -> Result<String, String> {
    let system = std::env::var_os("SystemRoot").ok_or("Windows folder not found.")?;
    let tool = PathBuf::from(system).join("System32").join("certutil.exe");
    let output = hidden(&mut Command::new(tool))
        .arg("-hashfile")
        .arg(path)
        .arg("SHA256")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "Could not check the download.")?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| line.split_whitespace().collect::<String>().to_ascii_lowercase())
        .find(|line| line.len() == 64 && line.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| "Could not check the download.".into())
}

/// Downloads the setup and verifies size and checksum. `progress` receives 0 to 100.
pub fn download(asset: &Asset, cancel: &AtomicBool, progress: impl Fn(u8)) -> Result<PathBuf, String> {
    let folder = update_folder();
    clean_up();
    std::fs::create_dir_all(&folder).map_err(|_| "Could not create a temporary folder.")?;
    let target = folder.join(SETUP_NAME);
    let curl = crate::compression_links::curl_path().map_err(|error| error.to_string())?;
    let mut child = hidden(&mut Command::new(curl))
        .args([
            "-q", "--silent", "--fail", "--location", "--max-redirs", "5", "--proto", "=https",
            "--connect-timeout", "10", "--max-time", "1800", "--header", "User-Agent: FilEx",
        ])
        .arg("--max-filesize")
        .arg(MAX_SETUP_BYTES.to_string())
        .arg("--output")
        .arg(&target)
        .arg("--url")
        .arg(&asset.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start the Windows downloader.")?;
    let discard = || {
        let _ = std::fs::remove_file(&target);
    };
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            discard();
            return Err("Cancelled".into());
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => {
                discard();
                return Err("The download did not finish. Check your internet connection.".into());
            }
            Ok(None) => {
                let done = std::fs::metadata(&target).map_or(0, |meta| meta.len());
                progress((done.saturating_mul(100) / asset.size).min(99) as u8);
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }
    progress(100);
    let size = std::fs::metadata(&target).map_or(0, |meta| meta.len());
    if size != asset.size {
        discard();
        return Err("The downloaded file has the wrong size and was not installed.".into());
    }
    if sha256_of(&target).inspect_err(|_| discard())? != asset.sha256 {
        discard();
        return Err("The downloaded file does not match its checksum and was not installed.".into());
    }
    Ok(target)
}

/// Starts the setup on its own; it closes FilEx, replaces the files and starts FilEx again.
pub fn install(setup: &Path) -> Result<(), String> {
    let mut command = Command::new(setup);
    command
        .args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RESTARTFILEX=1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000008); // DETACHED_PROCESS: keeps running after FilEx exits
    }
    command.spawn().map(|_| ()).map_err(|_| "Could not start the setup.".into())
}

/// Release notes as plain text for the update dialog: no Markdown marks, the first lines only.
fn short_notes(body: &str) -> String {
    let lines = body
        .lines()
        .map(|line| {
            line.trim()
                .trim_start_matches(['#', '>', ' '])
                .replace("**", "")
                .replace('`', "")
        })
        .filter(|line| !line.is_empty() && !line.starts_with("SHA-256"))
        .take(8)
        .collect::<Vec<_>>()
        .join("\n");
    lines.chars().take(600).collect()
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
        // A build number: 26.12.2-1 is the same release as 26.12.2.1, and newer than 26.12.2.
        assert!(is_newer("26.12.2.1", "26.12.2"));
        assert!(!is_newer("26.12.2.1", "26.12.2-1"));
        assert!(is_newer("26.12.3", "26.12.2-1"));
    }

    #[test]
    fn only_the_projects_own_checksummed_setup_is_accepted() {
        let sum = "a".repeat(64);
        let asset = |url: &str, digest: Option<String>| AssetInfo {
            name: SETUP_NAME.into(),
            browser_download_url: url.into(),
            size: 1000,
            digest,
        };
        let own = format!("https://github.com/{REPOSITORY}/releases/download/v1/{SETUP_NAME}");
        let good = pick_asset(&[asset(&own, Some(format!("sha256:{sum}")))]).unwrap();
        assert_eq!((good.size, good.sha256.as_str()), (1000, sum.as_str()));
        assert!(pick_asset(&[asset(&own, None)]).is_none());
        assert!(pick_asset(&[asset(&own, Some("sha256:abc".into()))]).is_none());
        assert!(pick_asset(&[asset("https://example.com/FilEx-Setup.exe", Some(format!("sha256:{sum}")))]).is_none());
        assert!(pick_asset(&[]).is_none());
    }

    #[test]
    fn sha256_of_a_file_is_computed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("abc.txt");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256_of(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn newer_stable_releases_are_reported() {
        let body = br#"{"tag_name":"v0.3.0","html_url":"https://github.com/x/y/releases/tag/v0.3.0"}"#;
        assert_eq!(
            parse(body, "0.1.0").unwrap(),
            Some(Release { version: "0.3.0".into(), url: "https://github.com/x/y/releases/tag/v0.3.0".into(), notes: String::new(), asset: None })
        );
        assert_eq!(parse(body, "0.3.0").unwrap(), None);
        let draft = br#"{"tag_name":"v9.0.0","html_url":"https://github.com/x/y","prerelease":true}"#;
        assert_eq!(parse(draft, "0.1.0").unwrap(), None);
        let foreign = br#"{"tag_name":"v9.0.0","html_url":"https://example.com/"}"#;
        assert!(parse(foreign, "0.1.0").is_err());
    }
}
