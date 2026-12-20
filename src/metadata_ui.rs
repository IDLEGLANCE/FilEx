use crate::history;
use crate::metadata::{self, Source};
use crate::settings::SharedSettings;
use crate::{AppPage, AppWindow, Metadata, MetadataField};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

pub(crate) type Import = Rc<dyn Fn(&AppWindow, Vec<PathBuf>)>;
type State = Rc<RefCell<Option<Arc<Source>>>>;

pub(crate) fn ready(ui: &AppWindow) -> bool {
    let panel = ui.global::<Metadata>();
    ui.get_active_page() == AppPage::Tools
        && ui.get_tools_section() == 1
        && !ui.get_dialog_open()
        && !ui.get_notice_open()
        && !ui.get_compression_tools_open()
        && !panel.get_loading()
        && !panel.get_saving()
}

fn row(field: &metadata::Field) -> MetadataField {
    MetadataField {
        label: field.label.as_str().into(),
        group: field.group.as_str().into(),
        value: field.value.chars().take(500).collect::<String>().into(),
        selected: field.selected,
    }
}

fn refresh_rows(rows: &VecModel<MetadataField>, source: &Source) {
    rows.set_vec(
        source
            .fields
            .iter()
            .filter(|field| field.selectable())
            .map(row)
            .collect::<Vec<_>>(),
    );
}

pub(crate) fn connect(ui: &AppWindow, settings: SharedSettings) -> Import {
    let state = State::default();
    let rows = Rc::new(VecModel::<MetadataField>::default());
    let panel = ui.global::<Metadata>();
    panel.set_fields(ModelRc::from(Rc::clone(&rows)));

    let load_state = Rc::clone(&state);
    let load_rows = Rc::clone(&rows);
    let import: Import = Rc::new(move |ui, mut paths| {
        if !ready(ui) {
            return;
        }
        let panel = ui.global::<Metadata>();
        if paths.len() != 1 {
            panel.set_message("Choose one image to remove metadata.".into());
            return;
        }
        let path = paths.pop().expect("single image");
        panel.set_loading(true);
        panel.set_message("".into());
        let weak = ui.as_weak();
        let result = Rc::clone(&load_state);
        let rows = Rc::clone(&load_rows);
        if let Err(error) = slint::spawn_local(async move {
            let (send, receive) = async_channel::bounded(1);
            let spawn = thread::Builder::new()
                .name("metadata-reader".into())
                .spawn(move || {
                    let source = Source::load(&path)
                        .map(Arc::new)
                        .map_err(|error| error.to_string());
                    let _ = send.send_blocking(source);
                });
            let loaded = match spawn {
                Ok(_) => receive
                    .recv()
                    .await
                    .unwrap_or_else(|_| Err("Metadata analysis stopped.".into())),
                Err(error) => Err(format!("Could not start metadata analysis. {error}")),
            };
            if let Some(ui) = weak.upgrade() {
                let panel = ui.global::<Metadata>();
                panel.set_loading(false);
                match loaded {
                    Ok(source) => {
                        panel.set_file_name(source.name().into());
                        panel.set_selected_count(0);
                        refresh_rows(&rows, &source);
                        result.replace(Some(source));
                    }
                    Err(error) => panel.set_message(error.into()),
                }
            }
        }) {
            panel.set_loading(false);
            panel.set_message(error.to_string().into());
        }
    });

    panel.on_can_drop(|data| data.has_file_paths());
    let weak = ui.as_weak();
    let open = Rc::clone(&import);
    panel.on_drop(move |data| {
        if let (Some(ui), Ok(paths)) = (weak.upgrade(), data.file_paths()) {
            open(&ui, paths.map(PathBuf::from).collect());
        }
    });
    let weak = ui.as_weak();
    let open = Rc::clone(&import);
    panel.on_browse(move || {
        let Some(ui) = weak.upgrade().filter(ready) else {
            return;
        };
        ui.set_dialog_open(true);
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Choose an image")
            .add_filter("Images", metadata::INPUT_EXTENSIONS)
            .set_parent(&ui.window().window_handle());
        let weak = ui.as_weak();
        let open = Rc::clone(&open);
        if let Err(error) = slint::spawn_local(async move {
            let path = dialog.pick_file().await;
            if let Some(ui) = weak.upgrade() {
                ui.set_dialog_open(false);
                if let Some(path) = path {
                    open(&ui, vec![path.path().to_owned()]);
                }
            }
        }) {
            ui.set_dialog_open(false);
            ui.global::<Metadata>()
                .set_message(error.to_string().into());
        }
    });
    let weak = ui.as_weak();
    let clear_state = Rc::clone(&state);
    let clear_rows = Rc::clone(&rows);
    panel.on_remove_file(move || {
        let Some(ui) = weak.upgrade().filter(ready) else {
            return;
        };
        clear_state.replace(None);
        clear_rows.set_vec(Vec::new());
        let panel = ui.global::<Metadata>();
        panel.set_file_name("".into());
        panel.set_selected_count(0);
        panel.set_message("".into());
    });
    let weak = ui.as_weak();
    let toggle_state = Rc::clone(&state);
    let toggle_rows = Rc::clone(&rows);
    panel.on_toggle(move |index, selected| {
        let (Some(ui), Ok(index)) = (weak.upgrade().filter(ready), usize::try_from(index)) else {
            return;
        };
        let mut state = toggle_state.borrow_mut();
        let Some(source) = state.as_mut().and_then(Arc::get_mut) else {
            return;
        };
        if let Some(field) = source
            .fields
            .iter_mut()
            .filter(|field| field.selectable())
            .nth(index)
        {
            field.selected = selected;
            toggle_rows.set_row_data(index, row(field));
            let panel = ui.global::<Metadata>();
            panel.set_selected_count(
                source.fields.iter().filter(|field| field.selected).count() as i32
            );
            panel.set_message("".into());
        }
    });
    let weak = ui.as_weak();
    let all_state = Rc::clone(&state);
    panel.on_select_all(move |selected| {
        let Some(ui) = weak.upgrade().filter(ready) else {
            return;
        };
        let mut state = all_state.borrow_mut();
        let Some(source) = state.as_mut().and_then(Arc::get_mut) else {
            return;
        };
        for field in &mut source.fields {
            field.selected = selected && field.selectable();
        }
        let panel = ui.global::<Metadata>();
        refresh_rows(&rows, source);
        panel.set_selected_count(if selected { rows.row_count() as i32 } else { 0 });
        panel.set_message("".into());
    });
    let weak = ui.as_weak();
    panel.on_save_copy(move || {
        let Some(ui) = weak.upgrade().filter(ready) else {
            return;
        };
        let panel = ui.global::<Metadata>();
        if panel.get_selected_count() == 0 {
            return;
        }
        let Some(source) = state.borrow().clone() else {
            return;
        };
        let settings = settings.borrow().clone();
        let removed = panel.get_selected_count();
        let weak = ui.as_weak();
        panel.set_message("".into());
        panel.set_saving(true);
        if let Err(error) = slint::spawn_local(async move {
            let (send, receive) = async_channel::bounded(1);
            let spawn = thread::Builder::new()
                .name("metadata-writer".into())
                .spawn(move || {
                    let reveal = settings.open_output_folder;
                    let keep_history = settings.keep_history;
                    let result = source
                        .save_copy(settings)
                        .map_err(|error| error.to_string());
                    let entry = match &result {
                        Ok(saved) => history::Entry::new(
                            history::Tool::Metadata,
                            history::Status::Done,
                            source.path(),
                        )
                        .with_output(saved)
                        .with_detail(format!("{removed} field(s) removed")),
                        Err(error) => history::Entry::new(
                            history::Tool::Metadata,
                            history::Status::Failed,
                            source.path(),
                        )
                        .with_detail(error.chars().take(200).collect::<String>()),
                    };
                    history::record(keep_history, [entry]);
                    let result = result.inspect(|saved| {
                        if reveal {
                            let _ = crate::output_folder::reveal_completed([(
                                source.path(),
                                saved.as_path(),
                            )]);
                        }
                    });
                    drop(source);
                    let _ = send.send_blocking(result);
                });
            let saved = match spawn {
                Ok(_) => receive
                    .recv()
                    .await
                    .unwrap_or_else(|_| Err("Saving stopped.".into())),
                Err(error) => Err(format!("Could not start saving. {error}")),
            };
            if let Some(ui) = weak.upgrade() {
                let panel = ui.global::<Metadata>();
                panel.set_saving(false);
                panel.set_message(match saved {
                    Ok(path) => format!(
                        "Saved {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                    .into(),
                    Err(error) => error.into(),
                });
            }
        }) {
            panel.set_saving(false);
            panel.set_message(error.to_string().into());
        }
    });
    import
}
