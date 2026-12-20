use crate::history::{self, Entry, Status, Tool};
use crate::{AppWindow, History, HistoryRow, show_message};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Called when the user repeats an entry: load the source again into the tool that made it.
pub(crate) type Repeat = Rc<dyn Fn(&AppWindow, Tool, PathBuf)>;

fn size_text(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KIB {
        format!("{bytes} B")
    } else if value < KIB * KIB {
        format!("{:.0} KiB", value / KIB)
    } else if value < KIB * KIB * KIB {
        format!("{:.1} MiB", value / (KIB * KIB))
    } else {
        format!("{:.2} GiB", value / (KIB * KIB * KIB))
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// One line under the file name: status, tool, formats, sizes and details.
fn describe(entry: &Entry) -> String {
    let mut parts = Vec::new();
    if entry.status != Status::Done {
        parts.push(entry.status.label().to_owned());
    }
    parts.push(entry.tool.label().to_owned());
    match (entry.from.as_str(), entry.to.as_str()) {
        ("", "") => {}
        (from, "") => parts.push(from.to_owned()),
        ("", to) => parts.push(to.to_owned()),
        (from, to) if from == to => parts.push(from.to_owned()),
        (from, to) => parts.push(format!("{from} → {to}")),
    }
    if entry.status == Status::Done {
        match (entry.source_bytes, entry.output_bytes) {
            (Some(before), Some(after)) if before > 0 => {
                let change = (after as f64 - before as f64) / before as f64 * 100.0;
                let sign = if change < 0.0 { "−" } else { "+" };
                parts.push(format!(
                    "{} → {} ({sign}{:.0}%)",
                    size_text(before),
                    size_text(after),
                    change.abs()
                ));
            }
            (_, Some(after)) => parts.push(size_text(after)),
            _ => {}
        }
    }
    if !entry.detail.is_empty() {
        parts.push(entry.detail.clone());
    }
    parts.join(" · ")
}

fn status_index(status: Status) -> i32 {
    match status {
        Status::Done => 0,
        Status::Skipped => 1,
        Status::Failed => 2,
        Status::Cancelled => 3,
    }
}

/// Tools ticked in the filter menu; none ticked means all tools.
#[derive(Clone, Copy, Default)]
struct ToolFilter {
    convert: bool,
    compress: bool,
    metadata: bool,
}

fn matches(entry: &Entry, tools: ToolFilter, status_filter: i32, query: &str) -> bool {
    let tool_ok = match entry.tool {
        _ if !(tools.convert || tools.compress || tools.metadata) => true,
        Tool::Convert => tools.convert,
        Tool::Compress => tools.compress,
        Tool::Metadata => tools.metadata,
    };
    let status_ok = match status_filter {
        1 => entry.status == Status::Done,
        2 => entry.status == Status::Skipped,
        3 => entry.status == Status::Failed,
        4 => entry.status == Status::Cancelled,
        _ => true,
    };
    if !tool_ok || !status_ok {
        return false;
    }
    let query = query.trim().to_lowercase();
    query.is_empty()
        || file_name(&entry.source).to_lowercase().contains(&query)
        || entry
            .output
            .as_deref()
            .is_some_and(|output| file_name(output).to_lowercase().contains(&query))
}

/// Windows file APIs return verbatim paths; Explorer wants the ordinary spelling.
fn shell_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

#[cfg(windows)]
fn reveal(path: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", shell_path(path)))
        .spawn()
        .map(drop)
}

#[cfg(not(windows))]
fn reveal(_: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "Opening folders is currently supported on Windows only.",
    ))
}

#[cfg(windows)]
pub(crate) fn open(path: &Path) -> std::io::Result<()> {
    std::process::Command::new("explorer.exe")
        .arg(shell_path(path))
        .spawn()
        .map(drop)
}

#[cfg(not(windows))]
fn open(_: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "Opening files is currently supported on Windows only.",
    ))
}

/// Stable identity of an entry, used to remember which results turned out to be missing.
fn identity(entry: &Entry) -> String {
    format!(
        "{}|{}|{}",
        entry.time,
        entry.source.display(),
        entry.output.as_deref().map_or_else(String::new, |path| path.display().to_string())
    )
}

pub(crate) fn connect(ui: &AppWindow, repeat: Repeat) {
    let shown: Rc<RefCell<Vec<Entry>>> = Rc::default();
    // Results that a click found moved or deleted; kept until the app closes.
    let missing: Rc<RefCell<HashSet<String>>> = Rc::default();
    let model = Rc::new(VecModel::<HistoryRow>::default());
    ui.global::<History>().set_rows(ModelRc::from(Rc::clone(&model)));

    let refresh = {
        let shown = Rc::clone(&shown);
        let missing = Rc::clone(&missing);
        let model = Rc::clone(&model);
        Rc::new(move |ui: &AppWindow| {
            let panel = ui.global::<History>();
            let entries = history::load();
            panel.set_total(entries.len() as i32);
            let (tools, status, query) = (
                ToolFilter {
                    convert: panel.get_filter_convert(),
                    compress: panel.get_filter_compress(),
                    metadata: panel.get_filter_metadata(),
                },
                panel.get_status_filter(),
                panel.get_search().to_string(),
            );
            let visible: Vec<Entry> = entries
                .into_iter()
                .filter(|entry| matches(entry, tools, status, &query))
                .collect();
            let missing = missing.borrow();
            model.set_vec(
                visible
                    .iter()
                    .map(|entry| {
                        let gone = missing.contains(&identity(entry));
                        let mut meta = describe(entry);
                        if gone {
                            meta.push_str(" · Moved or deleted");
                        }
                        HistoryRow {
                            title: file_name(&entry.source).into(),
                            meta: meta.into(),
                            when: entry.when.as_str().into(),
                            status: status_index(entry.status),
                            has_output: !gone && entry.output.as_deref().is_some_and(Path::is_file),
                            missing: gone,
                        }
                    })
                    .collect::<Vec<_>>(),
            );
            drop(missing);
            *shown.borrow_mut() = visible;
        })
    };

    let panel = ui.global::<History>();
    let weak = ui.as_weak();
    let update = Rc::clone(&refresh);
    panel.on_refresh(move || {
        if let Some(ui) = weak.upgrade() {
            update(&ui);
        }
    });

    let entry_at = {
        let shown = Rc::clone(&shown);
        move |index: i32| {
            usize::try_from(index)
                .ok()
                .and_then(|index| shown.borrow().get(index).cloned())
        }
    };

    // The result of this entry is gone: tell the user and mark the row.
    let report_missing = {
        let missing = Rc::clone(&missing);
        let refresh = Rc::clone(&refresh);
        Rc::new(move |ui: &AppWindow, entry: &Entry| {
            let name = entry
                .output
                .as_deref()
                .map_or_else(|| file_name(&entry.source), file_name);
            missing.borrow_mut().insert(identity(entry));
            notify(ui, &format!("{name} was moved or deleted"));
            refresh(ui);
        })
    };

    let weak = ui.as_weak();
    let lookup = entry_at.clone();
    let gone = Rc::clone(&report_missing);
    panel.on_show_in_folder(move |index| {
        let (Some(ui), Some(entry)) = (weak.upgrade(), lookup(index)) else {
            return;
        };
        let target = match entry.output.as_deref() {
            Some(output) if output.exists() => Some(output),
            Some(_) => None,
            // Failed or skipped jobs have no result: show the original instead.
            None => Some(entry.source.as_path()).filter(|path| path.exists()),
        };
        match target {
            Some(path) => {
                if let Err(error) = reveal(path) {
                    show_message(&ui, "Could not show the file", &error.to_string(), true);
                }
            }
            None if entry.output.is_some() => gone(&ui, &entry),
            None => notify(&ui, "The original file was moved or deleted"),
        }
    });

    let weak = ui.as_weak();
    let lookup = entry_at.clone();
    let gone = Rc::clone(&report_missing);
    panel.on_open_file(move |index| {
        let (Some(ui), Some(entry)) = (weak.upgrade(), lookup(index)) else {
            return;
        };
        match entry.output.as_deref().filter(|path| path.is_file()) {
            Some(path) => {
                if let Err(error) = open(path) {
                    show_message(&ui, "Could not open the file", &error.to_string(), true);
                }
            }
            None => gone(&ui, &entry),
        }
    });

    let weak = ui.as_weak();
    let lookup = entry_at.clone();
    panel.on_repeat(move |index| {
        let (Some(ui), Some(entry)) = (weak.upgrade(), lookup(index)) else {
            return;
        };
        if !entry.source.is_file() {
            notify(&ui, "The original file was moved or deleted");
            return;
        }
        repeat(&ui, entry.tool, entry.source);
    });

    let weak = ui.as_weak();
    let lookup = entry_at;
    let update = Rc::clone(&refresh);
    panel.on_remove(move |index| {
        let (Some(ui), Some(entry)) = (weak.upgrade(), lookup(index)) else {
            return;
        };
        history::remove(&entry);
        update(&ui);
    });

    let weak = ui.as_weak();
    let update = refresh;
    panel.on_clear(move || {
        if let Some(ui) = weak.upgrade() {
            history::clear();
            update(&ui);
        }
    });
}

/// Slides a short notice into the History tile.
fn notify(ui: &AppWindow, message: &str) {
    let panel = ui.global::<History>();
    panel.set_notice(message.into());
    panel.set_notice_count(panel.get_notice_count() + 1);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(tool: Tool, status: Status, source: &str) -> Entry {
        let mut entry = Entry::new(tool, status, Path::new(source));
        entry.source_bytes = Some(2_000_000);
        entry.output_bytes = Some(800_000);
        entry.from = "JPG".into();
        entry.to = "WEBP".into();
        entry
    }

    #[test]
    fn describes_done_and_failed_entries() {
        let done = entry(Tool::Convert, Status::Done, "photo.jpg");
        assert_eq!(describe(&done), "Convert · JPG → WEBP · 1.9 MiB → 781 KiB (−60%)");
        let mut failed = entry(Tool::Compress, Status::Failed, "photo.jpg");
        failed.detail = "Disk full".into();
        assert_eq!(describe(&failed), "Failed · Compress · JPG → WEBP · Disk full");
    }

    #[test]
    fn filters_by_tool_status_and_name() {
        let item = entry(Tool::Metadata, Status::Skipped, "C:/x/Holiday.JPG");
        let none = ToolFilter::default();
        let only = |convert, compress, metadata| ToolFilter { convert, compress, metadata };
        assert!(matches(&item, none, 0, ""));
        assert!(matches(&item, only(false, false, true), 2, "holiday"));
        assert!(matches(&item, only(true, false, true), 0, ""), "several tools can be combined");
        assert!(!matches(&item, only(true, true, false), 0, ""));
        assert!(!matches(&item, none, 1, ""));
        assert!(!matches(&item, none, 0, "invoice"));
    }

    #[test]
    fn shell_paths_drop_the_verbatim_prefix() {
        assert_eq!(shell_path(Path::new(r"\\?\C:\A\b.png")), r"C:\A\b.png");
        assert_eq!(shell_path(Path::new(r"C:\A\b.png")), r"C:\A\b.png");
    }
}
