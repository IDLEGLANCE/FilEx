//! Local history of finished, skipped and failed jobs. Stored beside the settings file.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const LIMIT: usize = 500;
static STORE: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tool {
    #[default]
    Convert,
    Compress,
    Metadata,
}

impl Tool {
    pub fn label(self) -> &'static str {
        match self {
            Self::Convert => "Convert",
            Self::Compress => "Compress",
            Self::Metadata => "Metadata",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    #[default]
    Done,
    Skipped,
    Failed,
    Cancelled,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Done => "Done",
            Self::Skipped => "Skipped",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// Seconds since the Unix epoch; used for ordering and identity.
    pub time: u64,
    /// Local date and time as shown to the user.
    pub when: String,
    pub tool: Tool,
    pub status: Status,
    pub source: PathBuf,
    pub output: Option<PathBuf>,
    pub source_bytes: Option<u64>,
    pub output_bytes: Option<u64>,
    pub from: String,
    pub to: String,
    /// Options for a finished job, or the reason for a failed one.
    pub detail: String,
}

impl Entry {
    pub fn new(tool: Tool, status: Status, source: &Path) -> Self {
        Self {
            time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs()),
            when: local_time(),
            tool,
            status,
            source: source.to_owned(),
            source_bytes: file_size(source),
            from: extension_label(source),
            ..Self::default()
        }
    }

    /// Attach the result file: its path, size and format.
    pub fn with_output(mut self, output: &Path) -> Self {
        self.output = Some(output.to_owned());
        self.output_bytes = file_size(output);
        self.to = extension_label(output);
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn with_target(mut self, format: &str) -> Self {
        self.to = format.to_owned();
        self
    }

    fn same(&self, other: &Self) -> bool {
        self.time == other.time
            && self.tool == other.tool
            && self.source == other.source
            && self.output == other.output
    }
}

fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|metadata| metadata.len())
}

fn extension_label(path: &Path) -> String {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_uppercase())
        .unwrap_or_default()
}

#[cfg(windows)]
fn local_time() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: GetLocalTime takes no arguments and returns a plain value.
    let now = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute
    )
}

#[cfg(not(windows))]
fn local_time() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
        .to_string()
}

fn path() -> Option<PathBuf> {
    crate::settings::data_directory().map(|directory| directory.join("history.json"))
}

fn read() -> Vec<Entry> {
    path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write(entries: &[Entry]) {
    let Some(path) = path() else { return };
    let Some(directory) = path.parent() else { return };
    if std::fs::create_dir_all(directory).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(entries) else {
        return;
    };
    // Write beside the target and rename so a crash never leaves a broken file.
    let temporary = path.with_extension("json.tmp");
    if std::fs::write(&temporary, bytes).is_ok() && std::fs::rename(&temporary, &path).is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
}

/// All stored entries, newest first.
pub fn load() -> Vec<Entry> {
    let _guard = STORE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut entries = read();
    entries.reverse();
    entries
}

/// Append entries when history is enabled. Failures to write are ignored on purpose:
/// history must never get in the way of a conversion.
pub fn record(enabled: bool, new: impl IntoIterator<Item = Entry>) {
    if !enabled {
        return;
    }
    let _guard = STORE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut entries = read();
    entries.extend(new);
    if entries.len() > LIMIT {
        entries.drain(..entries.len() - LIMIT);
    }
    write(&entries);
}

pub fn remove(entry: &Entry) {
    let _guard = STORE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut entries = read();
    entries.retain(|stored| !stored.same(entry));
    write(&entries);
}

pub fn clear() {
    let _guard = STORE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    write(&[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_names_are_short() {
        assert_eq!(extension_label(Path::new("a/b/photo.webp")), "WEBP");
        assert_eq!(Tool::Compress.label(), "Compress");
        assert_eq!(Status::Cancelled.label(), "Cancelled");
    }

    #[test]
    fn old_files_with_missing_fields_still_load() {
        let entries: Vec<Entry> =
            serde_json::from_str(r#"[{"time":5,"source":"x.png","tool":"Compress"}]"#).unwrap();
        assert_eq!(entries[0].tool, Tool::Compress);
        assert_eq!(entries[0].status, Status::Done);
    }
}
