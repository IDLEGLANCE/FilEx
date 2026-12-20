use crate::compression::Source;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tempfile::{NamedTempFile, TempDir};
use url::Url;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const DOWNLOAD_LIMIT: u64 = 64 * 1024 * 1024;
pub(crate) const LINK_TEXT_LIMIT: usize = 16 * 1024 * 1024;

pub(crate) fn is_shortcut(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("url"))
}

pub(crate) fn load_path(path: &Path, stop: &AtomicBool) -> Result<Source> {
    if !is_shortcut(path) {
        return Source::load(path);
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(65_537)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 65_536 {
        return Err("The internet shortcut is too large.".into());
    }
    let text = if let Some(utf16) = bytes.strip_prefix(&[0xff, 0xfe]) {
        String::from_utf16(
            &utf16
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect::<Vec<_>>(),
        )?
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let mut internet_shortcut = false;
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.starts_with('[') {
            internet_shortcut = line.eq_ignore_ascii_case("[InternetShortcut]");
        }
        if internet_shortcut
            && let Some((key, link)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("URL")
        {
            return load_link(link, stop);
        }
    }
    Err("This shortcut contains no image link.".into())
}

pub(crate) fn load_link(text: &str, stop: &AtomicBool) -> Result<Source> {
    if text.len() > LINK_TEXT_LIMIT {
        return Err("The link is too large.".into());
    }
    let mut entries = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let link = entries.next().ok_or("Paste or drop an image link.")?;
    if entries.next().is_some() {
        return Err("Use one link for the comparison.".into());
    }
    let url = Url::parse(link)
        .or_else(|error| {
            if link.starts_with("www.") {
                Url::parse(&format!("https://{link}"))
            } else {
                Err(error)
            }
        })
        .map_err(|_| "Use an image URL or a file link.")?;
    match url.scheme() {
        "file" => {
            let path = url
                .to_file_path()
                .map_err(|_| "This file link has no readable file path.")?;
            Source::load(&path)
        }
        "http" | "https" => {
            if !url.username().is_empty() || url.password().is_some() {
                return Err("Choose a link that can be opened without sign-in.".into());
            }
            if url.as_str().len() > 24_000 {
                return Err("The web address is too long.".into());
            }
            let name = url
                .path_segments()
                .and_then(Iterator::last)
                .unwrap_or_default();
            let name = percent_encoding::percent_decode_str(name).decode_utf8_lossy();
            let (_directory, file) = download(url.as_str(), stop)?;
            Source::load_download(&file, &name)
        }
        "data" => {
            let url =
                data_url::DataUrl::process(link).map_err(|_| "Invalid embedded image link.")?;
            let (bytes, _) = url
                .decode_to_vec()
                .map_err(|_| "Invalid embedded image data.")?;
            let mut file = NamedTempFile::new()?;
            file.write_all(&bytes)?;
            Source::load_download(file.path(), "Linked image")
        }
        _ => Err("Use a web link, a file link or an embedded image link.".into()),
    }
}

pub(crate) fn curl_path() -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        let windows = std::env::var_os("SystemRoot")
            .ok_or_else(|| io::Error::other("Windows folder unavailable."))?;
        Ok(PathBuf::from(windows).join("System32/curl.exe"))
    }
    #[cfg(not(windows))]
    Ok(PathBuf::from("curl"))
}

fn download(url: &str, stop: &AtomicBool) -> Result<(TempDir, PathBuf)> {
    let directory = tempfile::tempdir()?;
    let destination = directory.path().join("download");
    let mut command = Command::new(curl_path()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let max_size = DOWNLOAD_LIMIT.to_string();
    let mut child = command
        .args([
            "-q",
            "--silent",
            "--fail",
            "--location",
            "--max-redirs",
            "6",
            "--globoff",
            "--proto",
            "=http,https",
            "--proto-redir",
            "=http,https",
            "--max-filesize",
            &max_size,
            "--max-time",
            "25",
            "--connect-timeout",
            "8",
        ])
        .arg("--output")
        .arg(&destination)
        .arg("--url")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start the Windows link downloader.")?;

    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Err("Opening the link was cancelled.".into());
        }
        // Also bound transfers without a Content-Length on older system curl releases.
        if std::fs::metadata(&destination).is_ok_and(|info| info.len() > DOWNLOAD_LIMIT) {
            break Err("That file exceeds the 64 MiB limit for links.".into());
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok((directory, destination)),
            Ok(Some(status)) if status.code() == Some(63) => {
                return Err("That file exceeds the 64 MiB limit for links.".into());
            }
            Ok(Some(_)) => {
                return Err("Could not open the link. Check that the file is accessible.".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(35)),
            Err(error) => break Err(error.into()),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

pub(crate) fn downloads() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{
            FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
        };
        // The shell allocates the wide string and transfers ownership to this caller.
        let path = unsafe {
            let raw = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None)?;
            let path = std::ffi::OsString::from_wide(raw.as_wide());
            CoTaskMemFree(Some(raw.0.cast()));
            path
        };
        Ok(path.into())
    }
    #[cfg(not(windows))]
    Ok(std::env::home_dir()
        .ok_or("No default download folder.")?
        .join("Downloads"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn image_bytes() -> Vec<u8> {
        let mut bytes = io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(16, 9)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn links_recognize_bytes_and_open_an_internet_shortcut() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("test image.png");
        let bytes = image_bytes();
        std::fs::write(&file, &bytes).unwrap();
        let url = Url::from_file_path(&file).unwrap();
        let shortcut = directory.path().join("Example.url");
        std::fs::write(&shortcut, format!("[InternetShortcut]\r\nURL={url}\r\n")).unwrap();
        let stop = AtomicBool::new(false);
        assert_eq!(load_path(&shortcut, &stop).unwrap().original.width(), 16);
        let embedded = percent_encoding::percent_encode(&bytes, percent_encoding::NON_ALPHANUMERIC);
        let embed = load_link(&format!("data:application/octet-stream,{embedded}"), &stop).unwrap();
        assert_eq!(embed.original.height(), 9);
        assert!(load_link("data:image/png,%3Chtml%3E", &stop).is_err());
    }

    #[test]
    #[ignore = "opens a loopback HTTP listener and invokes the system downloader"]
    fn web_link_follows_a_redirect_and_uses_the_file_contents() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let png = image_bytes();
        let server = std::thread::spawn(move || {
            for attempt in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                    line.clear();
                }
                if attempt == 0 {
                    stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /asset\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len()).unwrap();
                    stream.write_all(&png).unwrap();
                }
            }
        });
        let source = load_link(
            &format!("http://{address}/redirect"),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(source.original.width(), 16);
        assert_eq!(source.name, "redirect.png");
        server.join().unwrap();
    }
}
