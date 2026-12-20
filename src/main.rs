#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

slint::include_modules!();

mod chrome;
mod compression;
mod compression_links;
mod compression_ui;
mod conversion;
mod conversion_ui;
mod explorer;
mod file_selection;
mod formats;
mod general;
mod glass;
mod history;
mod history_ui;
mod image_tools;
mod metadata;
mod metadata_ui;
mod native_drop;
mod output_folder;
mod recycle;
mod settings;
mod shell;
mod update;
mod webp_animation;
#[cfg(windows)]
mod windows_com;
#[cfg(windows)]
mod windows_drop;

use file_selection::{FileSelection, inspect_paths};
use formats::Group;
use image::imageops::{FilterType, blur, resize};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

type Selection = Arc<Mutex<FileSelection>>;

fn show_file_error(ui: &AppWindow, message: String) {
    show_message(ui, "Could not add files", &message, true);
}

fn capture_notice_backdrop(ui: &AppWindow) {
    if !ui.get_notice_open() {
        ui.set_notice_backdrop(blurred_window(ui, 16.0).unwrap_or_default());
    }
}

fn blurred_window(ui: &AppWindow, radius: f32) -> Option<Image> {
    let window = ui.window();
    let frame = window.take_snapshot().ok()?;
    let (width, height) = (frame.width(), frame.height());
    if width == 0 || height == 0 {
        return None;
    }
    let source =
        image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width, height, frame.as_bytes())?;
    // Sample the whole frame before blurring so fine outlines don't repeat in the backdrop.
    let scale = window.scale_factor();
    let reduction = (3.0 * scale).max(width.max(height) as f32 / 480.0);
    let width = ((width as f32 / reduction).round() as u32).max(1);
    let height = ((height as f32 / reduction).round() as u32).max(1);
    let reduced = resize(&source, width, height, FilterType::Triangle);
    let blurred = blur(&reduced, radius * scale / reduction);
    Some(Image::from_rgba8(
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(blurred.as_raw(), width, height),
    ))
}

fn show_import_notice(ui: &AppWindow, rejected: &[String]) {
    let details = rejected
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let remaining = rejected.len().saturating_sub(3);
    let details = if remaining > 0 {
        format!("{details}\n+ {remaining} more")
    } else {
        details
    };
    if !ui.get_import_notice_open() {
        capture_notice_backdrop(ui);
        ui.set_import_notice_details(details.into());
        ui.invoke_open_import_notice();
    } else {
        let previous = ui.get_import_notice_details();
        ui.set_import_notice_details(format!("{previous}\n{details}").into());
    }
}

fn show_message(ui: &AppWindow, title: &str, message: &str, error: bool) {
    let dialog = rfd::AsyncMessageDialog::new()
        .set_title(title)
        .set_description(message)
        .set_level(if error {
            rfd::MessageLevel::Error
        } else {
            rfd::MessageLevel::Info
        })
        .set_parent(&ui.window().window_handle());
    let _ = slint::spawn_local(async move {
        dialog.show().await;
    });
}

fn format_group(selection: &FileSelection, group: Group) -> FormatGroup {
    let files = selection.group(group);
    FormatGroup {
        label: group.label().into(),
        count: files.count as i32,
        options: formats::ui_options(&files.options),
        target: files
            .target
            .map_or_else(FormatOption::default, formats::Format::ui_option),
    }
}

fn refresh_files(ui: &AppWindow, selection: &FileSelection) {
    let groups = Group::ALL.map(|group| format_group(selection, group));
    let ready_count = selection.ready_count();
    let mut options_by_kind = HashMap::new();
    let mut rows = selection
        .files()
        .iter()
        .enumerate()
        .map(|(index, file)| FileItem {
            name: file.name.as_str().into(),
            location: file.display_path().into(),
            detail: if file.kind == formats::InputKind::Unknown {
                format!("{}  ·  {}", file.kind.label(), file.detail).into()
            } else {
                file.detail.as_str().into()
            },
            index: index as i32,
            group_index: Group::from_input(file.kind).map_or(-1, |group| group.index() as i32),
            heading: false,
            options: options_by_kind
                .entry((
                    file.kind,
                    formats::canonical_extension(
                        &file
                            .path
                            .extension()
                            .map(|extension| extension.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    ),
                ))
                .or_insert_with(|| {
                    let options = formats::for_selection(&[file.kind])
                        .into_iter()
                        .filter(|format| !formats::is_own_format(format, &file.path))
                        .collect::<Vec<_>>();
                    formats::ui_options(&options)
                })
                .clone(),
            target_override: file
                .target_override
                .map_or_else(FormatOption::default, formats::Format::ui_option),
        })
        .collect::<Vec<_>>();
    if ready_count > 1 {
        rows.sort_by_key(|file| (file.group_index < 0, file.group_index));
        let mut grouped = Vec::with_capacity(rows.len() + groups.len() + 1);
        let mut previous = None;
        for file in rows {
            if previous != Some(file.group_index) {
                previous = Some(file.group_index);
                grouped.push(FileItem {
                    heading: true,
                    group_index: file.group_index,
                    ..Default::default()
                });
            }
            grouped.push(file);
        }
        rows = grouped;
    }
    ui.set_format_groups(ModelRc::new(VecModel::from(groups.to_vec())));
    ui.set_selected_count(selection.files().len() as i32);
    ui.set_ready_count(ready_count as i32);
    ui.set_files(ModelRc::new(VecModel::from(rows)));
}

fn import_files(ui: &AppWindow, state: &Selection, paths: Vec<PathBuf>) {
    if paths.is_empty() || ui.get_converting() || ui.get_notice_open() {
        return;
    }
    let generation = state
        .lock()
        .expect("file selection lock poisoned")
        .generation();
    ui.set_import_jobs(ui.get_import_jobs() + 1);
    let weak = ui.as_weak();
    let state = Arc::clone(state);
    let worker = std::thread::Builder::new()
        .name("file-import".into())
        .spawn(move || {
            let mut batch = inspect_paths(paths);
            let engine = conversion::Engine::locate().ok();
            batch.files.retain_mut(|file| {
                file.kind = conversion::Engine::detect(engine.as_ref(), &file.path);
                if file.kind == formats::InputKind::Unknown {
                    batch
                        .rejected
                        .push(format!("{} — unsupported or unreadable file", file.name));
                    return false;
                }
                true
            });
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_import_jobs((ui.get_import_jobs() - 1).max(0));
                let mut selection = state.lock().expect("file selection lock poisoned");
                if selection.generation() != generation {
                    return;
                }
                if !batch.files.is_empty() {
                    selection.append(batch.files);
                    refresh_files(&ui, &selection);
                }
                drop(selection);
                if !batch.rejected.is_empty() {
                    show_import_notice(&ui, &batch.rejected);
                }
            });
        });
    if let Err(error) = worker {
        ui.set_import_jobs((ui.get_import_jobs() - 1).max(0));
        show_file_error(ui, format!("Could not check the files: {error}"));
    }
}

fn connect_file_selection(ui: &AppWindow) -> Selection {
    let state: Selection = Arc::default();
    let native_state = Arc::clone(&state);
    let weak = ui.as_weak();
    ui.on_can_drop_files(move |data| {
        weak.upgrade()
            .is_some_and(|ui| !ui.get_notice_open() && data.has_file_paths())
    });

    let weak = ui.as_weak();
    let selection = Arc::clone(&state);
    ui.on_choose_group_format(move |index, id| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let Some(group) = Group::from_index(index) else {
            return;
        };
        if ui.get_converting() || ui.get_dialog_open() || ui.get_import_jobs() > 0 {
            return;
        }
        let mut selection = selection.lock().expect("file selection lock poisoned");
        if selection.set_target(group, id.as_str()) {
            let groups = ui.get_format_groups();
            groups.set_row_data(group.index(), format_group(&selection, group));
        }
    });

    let weak = ui.as_weak();
    let selection = Arc::clone(&state);
    ui.on_choose_file_format(move |index, id| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let Ok(file_index) = usize::try_from(index) else {
            return;
        };
        if ui.get_converting() || ui.get_dialog_open() || ui.get_import_jobs() > 0 {
            return;
        }
        let mut selection = selection.lock().expect("file selection lock poisoned");
        if !selection.set_file_target(file_index, id.as_str()) {
            return;
        }
        let rows = ui.get_files();
        if let Some((row_index, mut row)) = rows
            .iter()
            .enumerate()
            .find(|(_, row)| !row.heading && row.index == index)
        {
            row.target_override = selection.files()[file_index]
                .target_override
                .map_or_else(FormatOption::default, formats::Format::ui_option);
            rows.set_row_data(row_index, row);
        }
    });

    let weak = ui.as_weak();
    let selection = Arc::clone(&state);
    ui.on_files_dropped(move |data| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        match data.file_paths() {
            Ok(paths) => import_files(&ui, &selection, paths.map(PathBuf::from).collect()),
            Err(error) => {
                show_file_error(&ui, format!("Could not read the dropped files: {error}"));
            }
        }
    });

    let weak = ui.as_weak();
    let selection = Arc::clone(&state);
    ui.on_browse_files(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() || ui.get_notice_open() {
            return;
        }
        ui.set_dialog_open(true);
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Add files")
            .set_parent(&ui.window().window_handle());
        let weak = ui.as_weak();
        let selection = Arc::clone(&selection);
        let task = slint::spawn_local(async move {
            let picked = dialog.pick_files().await;
            if let Some(ui) = weak.upgrade() {
                ui.set_dialog_open(false);
                if let Some(files) = picked {
                    import_files(
                        &ui,
                        &selection,
                        files
                            .into_iter()
                            .map(|file| file.path().to_owned())
                            .collect(),
                    );
                }
            }
        });
        if let Err(error) = task {
            ui.set_dialog_open(false);
            show_file_error(&ui, format!("Could not open the file dialog: {error}"));
        }
    });

    let weak = ui.as_weak();
    let selection = Arc::clone(&state);
    ui.on_remove_file(move |index| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_converting() {
            return;
        }
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let mut selection = selection.lock().expect("file selection lock poisoned");
        if selection.remove(index) {
            refresh_files(&ui, &selection);
        }
    });

    let weak = ui.as_weak();
    ui.on_clear_files(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_converting() {
            return;
        }
        let mut selection = state.lock().expect("file selection lock poisoned");
        selection.clear();
        refresh_files(&ui, &selection);
    });
    native_state
}

fn main() -> Result<(), slint::PlatformError> {
    let mut arguments: Vec<_> = std::env::args_os().skip(1).collect();
    // Windows autostart launches with `--tray`: stay hidden when the tray icon is on.
    let tray_start = arguments.iter().any(|argument| argument == "--tray");
    arguments.retain(|argument| argument != "--tray");
    if let Some(status) = explorer::handle_conversion(&arguments) {
        std::process::exit(status);
    }
    // Opening FilEx again brings the running window forward instead of starting a second one.
    if arguments.is_empty() && !shell::claim_instance(general::dispatch) {
        return Ok(());
    }
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .select()?;
    let ui = AppWindow::new()?;
    let examples = formats::EXPLORER_INPUTS
        .iter()
        .map(|(kind, extensions)| {
            let group = Group::from_input(*kind).expect("known input format");
            format!(
                "{} · {}",
                group.label(),
                extensions
                    .iter()
                    .take(8)
                    .map(|name| name.to_uppercase())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    ui.set_supported_file_examples(examples.into());
    let weak = ui.as_weak();
    ui.on_minimize_window(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window()
                .with_winit_window(|window| window.set_minimized(true));
        }
    });
    let selection = connect_file_selection(&ui);
    let settings = settings::connect(&ui, &selection);
    let start_hidden = general::connect(&ui, &settings, tray_start);
    let _conversion = conversion_ui::connect(&ui, Arc::clone(&selection), settings.clone());
    let metadata = metadata_ui::connect(&ui, settings.clone());
    let compression = compression_ui::connect(&ui, settings);
    let weak = ui.as_weak();
    ui.on_compression_capture_tools_backdrop(move || {
        weak.upgrade()
            .and_then(|ui| blurred_window(&ui, 13.0))
            .unwrap_or_default()
    });
    explorer::connect(&ui);
    if let Some(path) = explorer::input_path(arguments) {
        ui.set_active_page(AppPage::Convert);
        import_files(&ui, &selection, vec![path]);
    }
    chrome::connect(&ui);
    // "Repeat" in the history sends the original file back to the tool that made the entry.
    let repeat: history_ui::Repeat = {
        let selection = Arc::clone(&selection);
        let compress = Rc::clone(&compression.import);
        let metadata = Rc::clone(&metadata);
        Rc::new(move |ui, tool, path| match tool {
            history::Tool::Convert => {
                ui.set_active_page(AppPage::Convert);
                import_files(ui, &selection, vec![path]);
            }
            history::Tool::Compress => {
                ui.set_tools_section(0);
                ui.set_active_page(AppPage::Tools);
                compress(ui, compression_ui::Intake::Paths(vec![path]));
            }
            history::Tool::Metadata => {
                ui.set_tools_section(1);
                ui.set_active_page(AppPage::Tools);
                metadata(ui, vec![path]);
            }
        })
    };
    history_ui::connect(&ui, repeat);
    let import = Rc::clone(&compression.import);
    let tools_import: compression_ui::Import = Rc::new(move |ui, input| {
        if ui.get_tools_section() == 1 {
            if let compression_ui::Intake::Paths(paths) = input {
                metadata(ui, paths);
            }
        } else {
            import(ui, input);
        }
    });
    native_drop::connect(&ui, selection, tools_import)?;
    ui.show()?;
    if start_hidden {
        general::start_hidden(&ui);
    }
    slint::run_event_loop()?;
    ui.hide()
}
