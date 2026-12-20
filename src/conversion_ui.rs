use crate::conversion::{ConversionError, Engine};
use crate::history::{self, Entry, Status, Tool};
use crate::output_folder;
use crate::recycle::SourceFile;
use crate::settings::{OutputDirectories, SharedSettings};
use crate::{AppWindow, Selection, capture_notice_backdrop, refresh_files, show_message};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

pub struct ConversionSession {
    cancel: Arc<AtomicBool>,
    worker: Rc<RefCell<Option<JoinHandle<()>>>>,
}

impl Drop for ConversionSession {
    fn drop(&mut self) {
        // Closing the window also stops FFmpeg and cleans up its temporary output.
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.borrow_mut().take() {
            let _ = worker.join();
        }
    }
}

pub fn connect(
    ui: &AppWindow,
    selection: Selection,
    settings: SharedSettings,
) -> ConversionSession {
    let cancel = Arc::new(AtomicBool::new(false));
    let worker = Rc::new(RefCell::new(None::<JoinHandle<()>>));

    let weak = ui.as_weak();
    ui.on_show_conversion_result(move || {
        if let Some(ui) = weak.upgrade() {
            capture_notice_backdrop(&ui);
            ui.invoke_open_conversion_notice();
        }
    });

    let weak = ui.as_weak();
    let cancellation = Arc::clone(&cancel);
    let worker_slot = Rc::clone(&worker);
    ui.on_convert_files(move || {
        let Some(ui) = weak.upgrade() else { return; };
        if ui.get_converting() {
            cancellation.store(true, Ordering::Relaxed);
            ui.set_cancelling(true);
            return;
        }
        if ui.get_dialog_open() || ui.get_import_jobs() > 0 || ui.get_notice_open() { return; }
        let (inputs, unsupported) = {
            let selection = selection.lock().expect("file selection lock poisoned");
            let inputs = selection.conversion_plan();
            let unsupported = selection.files().len() - inputs.len();
            (inputs, unsupported)
        };
        if inputs.is_empty() { return; }
        let engine = match Engine::locate() {
            Ok(engine) => engine,
            Err(error) => { show_message(&ui, "FFmpeg unavailable", &error, true); return; }
        };
        // A completed worker can still own its JoinHandle until the next run.
        if let Some(previous) = worker_slot.borrow_mut().take() { let _ = previous.join(); }
        cancellation.store(false, Ordering::Relaxed);
        ui.set_conversion_progress(0);
        ui.set_conversion_result_label("".into());
        ui.set_cancelling(false);
        ui.set_converting(true);
        let cancel = Arc::clone(&cancellation);
        // Snapshot once: a running batch always uses the settings it started with.
        let settings = settings.borrow().clone();
        let selection = Arc::clone(&selection);
        let weak = ui.as_weak();
        let job = std::thread::Builder::new().name("file-conversion".into()).spawn(move || {
            let mut outputs = Vec::new();
            let mut recycle_candidates = Vec::new();
            let mut failures = Vec::new();
            let mut cancelled = false;
            let mut skipped = 0;
            let mut log = Vec::new();
            let mut directories = OutputDirectories::new(settings.clone());
            let total = inputs.len();
            for (index, (input, format)) in inputs.iter().enumerate() {
                let progress_ui = weak.clone();
                if cancel.load(Ordering::Relaxed) { cancelled = true; break; }
                let source = settings.recycle_originals.then(|| SourceFile::inspect(input));
                let result = directories.for_input(input).map_err(ConversionError::from).and_then(|directory| engine.convert_with(input, Some(&directory), format, settings.collision, settings.watermark, &cancel, move |fraction| {
                    let percent = (((index as f32 + fraction) / total as f32) * 100.0).round() as i32;
                    let _ = progress_ui.upgrade_in_event_loop(move |ui| ui.set_conversion_progress(percent));
                }));
                let target = format.extension.to_uppercase();
                match result {
                    Ok(path) => {
                        log.push(Entry::new(Tool::Convert, Status::Done, input).with_output(&path));
                        if let Some(source) = source {
                            recycle_candidates.push((input.clone(), path.clone(), source));
                        }
                        outputs.push((input.clone(), path));
                    }
                    Err(ConversionError::Cancelled) => {
                        log.push(Entry::new(Tool::Convert, Status::Cancelled, input).with_target(&target));
                        cancelled = true;
                        break;
                    }
                    Err(ConversionError::Skipped) => {
                        log.push(Entry::new(Tool::Convert, Status::Skipped, input).with_target(&target).with_detail("Output already exists"));
                        skipped += 1;
                    }
                    Err(ConversionError::Failed(error)) => {
                        log.push(Entry::new(Tool::Convert, Status::Failed, input).with_target(&target).with_detail(error.chars().take(200).collect::<String>()));
                        failures.push(format!("{}: {}", input.file_name().unwrap_or_default().to_string_lossy(), error.chars().take(700).collect::<String>()));
                    }
                }
            }
            history::record(settings.keep_history, log);
            cancelled |= cancel.load(Ordering::Relaxed);
            let recycling_skipped = !recycle_candidates.is_empty() && (cancelled || !failures.is_empty());
            let mut recycled = BTreeSet::new();
            let mut recycle_errors = Vec::new();
            if !recycling_skipped {
                for (input, output, source) in recycle_candidates {
                    if cancel.load(Ordering::Relaxed) {
                        cancelled = true;
                        break;
                    }
                    let result = source.and_then(|source| {
                        if !output.is_file() {
                            return Err(std::io::Error::other("The converted file is no longer available."));
                        }
                        source.recycle(&input, Arc::clone(&cancel))
                    });
                    match result {
                        Ok(()) => { recycled.insert(input); }
                        Err(error) => recycle_errors.push(format!("{}: {error}", input.file_name().unwrap_or_default().to_string_lossy())),
                    }
                }
            }
            cancelled |= cancel.load(Ordering::Relaxed);
            let mut folder_errors = Vec::new();
            // Only completed files count. Cancellation does not open Explorer windows.
            let reveal_folders = settings.open_output_folder && !outputs.is_empty() && !cancelled && !cancel.load(Ordering::Relaxed);
            if reveal_folders {
                folder_errors = output_folder::reveal_completed(
                    outputs.iter().map(|(input, output)| (input.as_path(), output.as_path())),
                );
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let cancelled = cancelled || cancel.load(Ordering::Relaxed);
                let clear_list = settings.clear_list_when_finished
                    && !cancelled
                    && outputs.len() == total;
                if clear_list || !recycled.is_empty() {
                    let mut selection = selection.lock().expect("file selection lock poisoned");
                    if clear_list && unsupported == 0 {
                        selection.clear();
                    } else {
                        let converted_sources = if clear_list {
                            outputs.iter().map(|(input, _)| input.as_path()).collect::<BTreeSet<_>>()
                        } else {
                            BTreeSet::new()
                        };
                        selection.retain(|path| !recycled.contains(path) && !converted_sources.contains(path));
                    }
                    refresh_files(&ui, &selection);
                }
                ui.set_converting(false);
                ui.set_cancelling(false);
                let mut message = format!("{} file(s) converted.", outputs.len());
                if skipped > 0 { message.push_str(&format!("\n{skipped} file(s) skipped because the output already exists.")); }
                if unsupported > 0 { message.push_str(&format!("\n{unsupported} unsupported file(s) left in the list.")); }
                if !cancelled { ui.set_conversion_progress(100); }
                if cancelled { message.push_str("\nCancelled. Completed files were kept; unfinished output was removed."); }
                if !outputs.is_empty() {
                    message.push_str("\n\nSaved to:\n");
                    for (_, path) in outputs.iter().take(5) { message.push_str(&format!("{}\n", path.display())); }
                    if outputs.len() > 5 { message.push_str(&format!("…and {} more.\n", outputs.len() - 5)); }
                }
                if !failures.is_empty() {
                    message.push_str(&format!("\n{} file(s) could not be converted:\n{}", failures.len(), failures.iter().take(5).cloned().collect::<Vec<_>>().join("\n")));
                }
                if !recycled.is_empty() {
                    message.push_str(&format!("\n{} original file(s) moved to the Recycle Bin.", recycled.len()));
                }
                if recycling_skipped {
                    message.push_str("\nOriginal files kept because the run did not finish successfully.");
                }
                if !recycle_errors.is_empty() {
                    message.push_str(&format!("\n{} original file(s) could not be moved to the Recycle Bin:\n{}", recycle_errors.len(), recycle_errors.iter().take(5).cloned().collect::<Vec<_>>().join("\n")));
                }
                if !folder_errors.is_empty() { message.push_str(&format!("\nCould not open {} output folder(s): {}", folder_errors.len(), folder_errors[0])); }
                let has_errors = !failures.is_empty() || !recycle_errors.is_empty() || !folder_errors.is_empty();
                let title = if cancelled { "Conversion cancelled" } else { "Conversion finished" };
                let label = if cancelled || has_errors || skipped > 0 || unsupported > 0 {
                    "Review conversion results".into()
                } else {
                    format!("{} converted · Details", outputs.len())
                };
                ui.set_conversion_result_title(title.into());
                ui.set_conversion_result_details(message.into());
                ui.set_conversion_result_label(label.into());
                if !cancelled && (!outputs.is_empty() || !failures.is_empty()) {
                    let text = if failures.is_empty() {
                        format!("{} file(s) converted", outputs.len())
                    } else {
                        format!("{} converted, {} failed", outputs.len(), failures.len())
                    };
                    crate::general::notify_finished(&ui, settings.notify_when_finished, &text);
                }
                if !reveal_folders || cancelled || !folder_errors.is_empty() {
                    ui.invoke_show_conversion_result();
                }
            });
        });
        match job {
            Ok(job) => *worker_slot.borrow_mut() = Some(job),
            Err(error) => {
                ui.set_converting(false);
                show_message(&ui, "Could not start conversion", &error.to_string(), true);
            }
        }
    });
    ConversionSession { cancel, worker }
}
