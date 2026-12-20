use crate::formats::{Format, Group};
use crate::{
    AppWindow, Appearance, AppearanceOptions, DefaultFormatSetting, Selection, refresh_files,
    show_message,
};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Destination {
    #[default]
    SourceConverted,
    SourceFolder,
    Custom(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum CollisionPolicy {
    #[default]
    AddNumber,
    Skip,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AppearanceSettings {
    animations: bool,
    liquid_glass: bool,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            animations: true,
            liquid_glass: true,
        }
    }
}

impl From<AppearanceSettings> for AppearanceOptions {
    fn from(value: AppearanceSettings) -> Self {
        Self {
            animations: value.animations,
            liquid_glass: value.liquid_glass,
        }
    }
}

impl From<AppearanceOptions> for AppearanceSettings {
    fn from(value: AppearanceOptions) -> Self {
        Self {
            animations: value.animations,
            liquid_glass: value.liquid_glass,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartupPage {
    #[default]
    Convert = 0,
    Tools = 1,
    History = 2,
    Last = 3,
}

/// Outer window position and size in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub destination: Destination,
    pub collision: CollisionPolicy,
    pub batch_folders: bool,
    pub watermark: bool,
    pub keep_history: bool,
    pub open_output_folder: bool,
    pub recycle_originals: bool,
    pub clear_list_when_finished: bool,
    pub startup_page: StartupPage,
    pub last_page: u8,
    pub notify_when_finished: bool,
    pub remember_window: bool,
    pub window: Option<WindowPlacement>,
    pub start_with_windows: bool,
    pub tray_icon: bool,
    pub check_updates: bool,
    pub(crate) appearance: AppearanceSettings,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub(crate) default_formats: HashMap<Group, String>,
    pub(crate) tool_colors: [String; 6],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            destination: Destination::default(),
            collision: CollisionPolicy::default(),
            batch_folders: false,
            watermark: false,
            keep_history: true,
            open_output_folder: true,
            recycle_originals: false,
            clear_list_when_finished: false,
            startup_page: StartupPage::default(),
            last_page: 0,
            notify_when_finished: true,
            remember_window: true,
            window: None,
            start_with_windows: false,
            tray_icon: false,
            check_updates: false,
            appearance: AppearanceSettings::default(),
            default_formats: HashMap::new(),
            tool_colors: [
                "#FFFFFF", "#000000", "#FF3636", "#FFD54A", "#2B80FF", "#37CA73",
            ]
            .map(str::to_owned),
        }
    }
}

impl Settings {
    fn preferred_format(&self, group: Group) -> Option<&'static Format> {
        let id = self
            .default_formats
            .get(&group)
            .map_or(group.preferred_output(), String::as_str);
        group
            .default_options()
            .find(|format| format.id == id)
            .or_else(|| {
                group
                    .default_options()
                    .find(|format| format.id == group.preferred_output())
            })
    }

    /// Output file name stem for saved images: the original stem, plus "-FilEx" when enabled.
    pub fn image_stem(&self, stem: &std::ffi::OsStr) -> std::ffi::OsString {
        let mut stem = stem.to_os_string();
        if self.watermark {
            stem.push("-FilEx");
        }
        stem
    }

    pub fn output_directory(&self, input: &Path) -> PathBuf {
        match &self.destination {
            Destination::SourceConverted => input.parent().unwrap().join("Converted"),
            Destination::SourceFolder => input.parent().unwrap().to_owned(),
            Destination::Custom(path) => path.clone(),
        }
    }
}

/// A run shares one uniquely reserved batch folder for each destination root.
pub struct OutputDirectories {
    settings: Settings,
    batches: HashMap<PathBuf, PathBuf>,
}

impl OutputDirectories {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            batches: HashMap::new(),
        }
    }

    pub fn for_input(&mut self, input: &Path) -> std::io::Result<PathBuf> {
        let base = self.settings.output_directory(input);
        if !self.settings.batch_folders {
            return Ok(base);
        }
        std::fs::create_dir_all(&base)?;
        let base = base.canonicalize()?;
        if let Some(directory) = self.batches.get(&base) {
            return Ok(directory.clone());
        }
        for number in 1..100_000 {
            let directory = base.join(format!("Batch-{number:03}"));
            match std::fs::create_dir(&directory) {
                Ok(()) => {
                    self.batches.insert(base, directory.clone());
                    return Ok(directory);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(std::io::Error::other(
            "Too many batch folders in the output directory.",
        ))
    }
}

/// Folder for FilEx's own data (settings, history).
pub(crate) fn data_directory() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(|path| PathBuf::from(path).join("FilEx"))
}

fn settings_path() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(|path| PathBuf::from(path).join("FilEx/settings.json"))
        .ok_or_else(|| "The local app data directory is unavailable.".into())
}

fn load(path: &Path) -> Result<Settings, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Settings::default());
        }
        Err(error) => return Err(error.to_string()),
    };
    let settings: Settings = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if matches!(&settings.destination, Destination::Custom(path) if !path.is_absolute()) {
        return Err("The saved output directory must be an absolute path.".into());
    }
    Ok(settings)
}

pub fn load_current() -> Result<Settings, String> {
    settings_path().and_then(|path| load(&path))
}

fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let directory = path.parent().ok_or("Settings directory is missing.")?;
    std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec_pretty(settings).map_err(|error| error.to_string())?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(directory).map_err(|error| error.to_string())?;
    temporary
        .write_all(&bytes)
        .map_err(|error| error.to_string())?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    temporary.persist(path).map_err(|error| error.to_string())?;
    Ok(())
}

pub type SharedSettings = Rc<RefCell<Settings>>;

fn refresh(ui: &AppWindow, settings: &Settings) {
    ui.set_compression_color_presets(ModelRc::new(VecModel::from(
        settings
            .tool_colors
            .each_ref()
            .map(|value| value.as_str().into())
            .to_vec(),
    )));
    ui.global::<Appearance>()
        .set_options(settings.appearance.into());
    let (index, label, hint) = match &settings.destination {
        Destination::SourceConverted => (
            0,
            "Source / Converted".to_owned(),
            "A Converted folder beside each source file".to_owned(),
        ),
        Destination::SourceFolder => (
            1,
            "Beside source".to_owned(),
            "Save directly beside each source file".to_owned(),
        ),
        Destination::Custom(path) => (
            2,
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
            path.to_string_lossy().into_owned(),
        ),
    };
    ui.set_destination_index(index);
    ui.set_destination_label(label.into());
    ui.set_destination_hint(hint.into());
    ui.set_collision_policy(if settings.collision == CollisionPolicy::Skip {
        1
    } else {
        0
    });
    ui.set_batch_folders(settings.batch_folders);
    ui.set_watermark(settings.watermark);
    ui.set_keep_history(settings.keep_history);
    ui.set_open_output_folder(settings.open_output_folder);
    ui.set_recycle_originals(settings.recycle_originals);
    ui.set_clear_list_when_finished(settings.clear_list_when_finished);
    crate::general::show(ui, settings);
    let rows = Group::ALL.map(|group| {
        let options: Vec<_> = group.default_options().collect();
        let selected = settings.preferred_format(group);
        DefaultFormatSetting {
            label: group.label().into(),
            value: selected.map_or("", |format| format.label).into(),
            choices: ModelRc::new(VecModel::from(
                options
                    .iter()
                    .map(|format| format.label.into())
                    .collect::<Vec<_>>(),
            )),
            index: options
                .iter()
                .position(|format| selected.is_some_and(|target| target.id == format.id))
                .map_or(-1, |index| index as i32),
        }
    });
    ui.set_default_format_settings(ModelRc::new(VecModel::from(rows.to_vec())));
}

/// Saves a change that needs no visible reaction (window position, last page).
pub(crate) fn store(state: &SharedSettings, change: impl FnOnce(&mut Settings)) {
    let mut candidate = state.borrow().clone();
    change(&mut candidate);
    if settings_path().and_then(|path| save(&path, &candidate)).is_ok() {
        *state.borrow_mut() = candidate;
    }
}

pub(crate) fn commit(ui: &AppWindow, state: &SharedSettings, candidate: Settings) -> bool {
    let result = settings_path().and_then(|path| save(&path, &candidate));
    match result {
        Ok(()) => {
            refresh(ui, &candidate);
            *state.borrow_mut() = candidate;
            true
        }
        Err(error) => {
            show_message(ui, "Could not save settings", &error, true);
            false
        }
    }
}

fn apply_format_defaults(ui: &AppWindow, selection: &Selection, settings: &Settings) {
    let mut selection = selection.lock().expect("file selection lock poisoned");
    selection.set_preferred_formats(Group::ALL.map(|group| settings.preferred_format(group)));
    refresh_files(ui, &selection);
}

pub fn connect(ui: &AppWindow, selection: &Selection) -> SharedSettings {
    let settings = match load_current() {
        Ok(settings) => settings,
        Err(error) => {
            show_message(
                ui,
                "Could not load settings",
                &format!("Default settings are active.\n\n{error}"),
                true,
            );
            Settings::default()
        }
    };
    refresh(ui, &settings);
    apply_format_defaults(ui, selection, &settings);
    let state = Rc::new(RefCell::new(settings));
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.on_compression_save_color(move |value| {
        let Some(ui) = weak.upgrade() else {
            return "Could not save this color.".into();
        };
        let Some(value) = crate::image_tools::normalize_color(value.as_str()) else {
            return "Enter a color such as #AABBCC.".into();
        };
        let mut candidate = preferences.borrow().clone();
        let last = candidate
            .tool_colors
            .iter()
            .position(|color| color == &value)
            .unwrap_or(5);
        if last == 0 {
            return "".into();
        }
        candidate.tool_colors[..=last].rotate_right(1);
        candidate.tool_colors[0] = value;
        if commit(&ui, &preferences, candidate) {
            "".into()
        } else {
            "Could not save this color.".into()
        }
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.global::<Appearance>().on_save_options(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let appearance = ui.global::<Appearance>();
        let mut candidate = preferences.borrow().clone();
        let next = appearance.get_options().into();
        if candidate.appearance != next {
            candidate.appearance = next;
            if !commit(&ui, &preferences, candidate) {
                appearance.set_options(preferences.borrow().appearance.into());
            }
        }
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    let selection = Arc::clone(selection);
    ui.on_select_default_format(move |group_index, option| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() {
            return;
        }
        let (Some(group), Ok(option)) = (Group::from_index(group_index), usize::try_from(option))
        else {
            return;
        };
        let Some(format) = group.default_options().nth(option) else {
            return;
        };
        let mut candidate = preferences.borrow().clone();
        candidate.default_formats.insert(group, format.id.into());
        if commit(&ui, &preferences, candidate) {
            apply_format_defaults(&ui, &selection, &preferences.borrow());
        }
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.on_select_destination(move |index| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() {
            return;
        }
        let mut candidate = preferences.borrow().clone();
        match index {
            0 | 1 => {
                candidate.destination = if index == 0 {
                    Destination::SourceConverted
                } else {
                    Destination::SourceFolder
                };
                commit(&ui, &preferences, candidate);
            }
            2 => {
                let mut dialog = rfd::AsyncFileDialog::new()
                    .set_title("Choose default output folder")
                    .set_parent(&ui.window().window_handle());
                if let Destination::Custom(path) = &candidate.destination {
                    dialog = dialog.set_directory(path);
                }
                ui.set_dialog_open(true);
                let weak = ui.as_weak();
                let preferences = Rc::clone(&preferences);
                if let Err(error) = slint::spawn_local(async move {
                    let picked = dialog.pick_folder().await;
                    if let Some(ui) = weak.upgrade() {
                        ui.set_dialog_open(false);
                        if let Some(folder) = picked {
                            candidate.destination = Destination::Custom(folder.path().to_owned());
                            commit(&ui, &preferences, candidate);
                        }
                    }
                }) {
                    ui.set_dialog_open(false);
                    show_message(&ui, "Output folder", &error.to_string(), true);
                }
            }
            _ => {}
        }
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.on_change_collision_policy(move |index| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() {
            return;
        }
        let policy = match index {
            0 => CollisionPolicy::AddNumber,
            1 => CollisionPolicy::Skip,
            _ => return,
        };
        let mut candidate = preferences.borrow().clone();
        candidate.collision = policy;
        commit(&ui, &preferences, candidate);
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.on_change_batch_folders(move |checked| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() {
            return;
        }
        let mut candidate = preferences.borrow().clone();
        candidate.batch_folders = checked;
        commit(&ui, &preferences, candidate);
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.on_change_watermark(move |checked| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() {
            return;
        }
        let mut candidate = preferences.borrow().clone();
        candidate.watermark = checked;
        commit(&ui, &preferences, candidate);
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.on_change_keep_history(move |checked| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() {
            return;
        }
        let mut candidate = preferences.borrow().clone();
        candidate.keep_history = checked;
        commit(&ui, &preferences, candidate);
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.on_change_open_output_folder(move |checked| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() {
            return;
        }
        let mut candidate = preferences.borrow().clone();
        candidate.open_output_folder = checked;
        commit(&ui, &preferences, candidate);
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.on_change_recycle_originals(move |checked| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() {
            return;
        }
        let mut candidate = preferences.borrow().clone();
        candidate.recycle_originals = checked;
        commit(&ui, &preferences, candidate);
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(&state);
    ui.on_change_clear_list_when_finished(move |checked| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_dialog_open() || ui.get_converting() {
            return;
        }
        let mut candidate = preferences.borrow().clone();
        candidate.clear_list_when_finished = checked;
        commit(&ui, &preferences, candidate);
    });
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_missing_fields_use_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        assert_eq!(load(&path).unwrap(), Settings::default());
        let settings = Settings {
            destination: Destination::Custom(directory.path().join("Grüße 日本語")),
            collision: CollisionPolicy::Skip,
            batch_folders: true,
            watermark: true,
            keep_history: false,
            open_output_folder: false,
            recycle_originals: true,
            clear_list_when_finished: true,
            startup_page: StartupPage::Last,
            last_page: 2,
            notify_when_finished: false,
            remember_window: false,
            window: Some(WindowPlacement { x: -20, y: 40, width: 900, height: 640 }),
            start_with_windows: true,
            tray_icon: true,
            check_updates: true,
            appearance: AppearanceSettings {
                animations: false,
                liquid_glass: false,
            },
            default_formats: HashMap::from([
                (Group::Image, "webp".into()),
                (Group::Audio, "wav".into()),
            ]),
            tool_colors: [
                "#DA8106", "#FFFFFF", "#000000", "#FF3636", "#FFD54A", "#2B80FF",
            ]
            .map(str::to_owned),
        };
        save(&path, &settings).unwrap();
        assert_eq!(load(&path).unwrap(), settings);
        save(&path, &Settings::default()).unwrap();
        assert_eq!(load(&path).unwrap(), Settings::default());
        std::fs::write(&path, b"{}").unwrap();
        assert_eq!(load(&path).unwrap(), Settings::default());
        std::fs::write(&path, br#"{"open_output_folder":false}"#).unwrap();
        let old_settings = load(&path).unwrap();
        assert!(!old_settings.recycle_originals);
        assert!(!old_settings.clear_list_when_finished);
        assert_eq!(old_settings.appearance, AppearanceSettings::default());
        assert_eq!(
            old_settings.preferred_format(Group::Image).unwrap().id,
            "jpg"
        );
        std::fs::write(
            &path,
            br#"{"default_formats":{"image":"webp","video":"hevc","audio":"flac"}}"#,
        )
        .unwrap();
        let preferred = load(&path).unwrap();
        assert_eq!(preferred.preferred_format(Group::Image).unwrap().id, "webp");
        assert_eq!(preferred.preferred_format(Group::Video).unwrap().id, "hevc");
        assert_eq!(preferred.preferred_format(Group::Audio).unwrap().id, "mp3");
        std::fs::write(
            &path,
            br#"{"appearance":{"light_rays":false,"background":"blue_waves","distortion":0,"blur":100,"outline_animation":true,"liquid_glass":false}}"#,
        )
        .unwrap();
        let appearance = load(&path).unwrap().appearance;
        assert!(appearance.animations);
        assert!(!appearance.liquid_glass);
        std::fs::write(&path, b"broken").unwrap();
        assert!(load(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
    }

    #[test]
    fn destinations_resolve_per_source_and_reject_relative_custom_paths() {
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().join("source.mp4");
        let mut settings = Settings::default();
        assert_eq!(
            settings.output_directory(&input),
            directory.path().join("Converted")
        );
        settings.destination = Destination::SourceFolder;
        assert_eq!(settings.output_directory(&input), directory.path());
        let path = directory.path().join("settings.json");
        settings.destination = Destination::Custom(PathBuf::from("relative"));
        save(&path, &settings).unwrap();
        assert!(load(&path).is_err());
    }

    #[test]
    fn batches_share_a_directory_per_root_and_reserve_new_runs() {
        let directory = tempfile::tempdir().unwrap();
        let settings = Settings {
            batch_folders: true,
            ..Settings::default()
        };
        let first = directory.path().join("one.mp4");
        let second = directory.path().join("two.mp4");
        let mut run = OutputDirectories::new(settings.clone());
        let batch = run.for_input(&first).unwrap();
        assert_eq!(batch.file_name().unwrap(), "Batch-001");
        assert_eq!(run.for_input(&second).unwrap(), batch);
        let next = OutputDirectories::new(settings.clone())
            .for_input(&first)
            .unwrap();
        assert_eq!(next.file_name().unwrap(), "Batch-002");
        assert_ne!(
            run.for_input(&directory.path().join("other/three.mp4"))
                .unwrap(),
            batch
        );
        assert!(batch.is_dir());
    }
}
