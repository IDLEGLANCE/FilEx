//! General and About settings: startup page, window memory, tray, autostart, updates.

use crate::settings::{self, SharedSettings, Settings, StartupPage, WindowPlacement};
use crate::shell::{self, Event};
use crate::{AppPage, AppWindow, General, capture_notice_backdrop, history_ui, show_message, update};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

thread_local! {
    /// The window and settings that tray and instance events act on (main thread only).
    static CONTEXT: RefCell<Option<(slint::Weak<AppWindow>, SharedSettings)>> = const { RefCell::new(None) };
}

/// Called from any thread; the work happens on the UI thread.
pub fn dispatch(event: Event) {
    let _ = slint::invoke_from_event_loop(move || {
        let context = CONTEXT.with(|context| context.borrow().clone());
        let Some((weak, state)) = context else {
            return;
        };
        let Some(ui) = weak.upgrade() else {
            return;
        };
        match event {
            Event::Open => show_window(&ui),
            Event::Exit => {
                save_placement(&ui, &state);
                let _ = slint::quit_event_loop();
            }
        }
    });
}

pub fn show_window(ui: &AppWindow) {
    ui.set_hidden_to_tray(false);
    ui.window().with_winit_window(|window| {
        window.set_visible(true);
        window.set_minimized(false);
        window.focus_window();
    });
    ui.invoke_refresh_chrome();
}

fn hide_window(ui: &AppWindow, state: &SharedSettings) {
    save_placement(ui, state);
    ui.set_hidden_to_tray(true);
    ui.window().with_winit_window(|window| window.set_visible(false));
}

/// Hides the freshly shown window once the event loop runs (autostart into the tray).
pub fn start_hidden(ui: &AppWindow) {
    ui.set_hidden_to_tray(true);
    let weak = ui.as_weak();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().with_winit_window(|window| window.set_visible(false));
        }
    });
}

pub fn window_is_active(ui: &AppWindow) -> bool {
    !ui.get_hidden_to_tray()
        && ui
            .window()
            .with_winit_window(|window| {
                window.has_focus()
                    && window.is_visible().unwrap_or(true)
                    && !window.is_minimized().unwrap_or(false)
            })
            .unwrap_or(false)
}

/// A Windows notification, only when the user is not already looking at FilEx.
pub fn notify_finished(ui: &AppWindow, enabled: bool, message: &str) {
    if enabled && !window_is_active(ui) {
        shell::notify("FilEx", message);
    }
}

fn save_placement(ui: &AppWindow, state: &SharedSettings) {
    if !state.borrow().remember_window {
        return;
    }
    let window = ui.window();
    let (position, size) = (window.position(), window.size());
    if window.is_minimized() || window.is_maximized() || size.width < 200 || size.height < 200 {
        return;
    }
    let placement = WindowPlacement {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    };
    if state.borrow().window != Some(placement) {
        settings::store(state, |settings| settings.window = Some(placement));
    }
}

fn restore_placement(ui: &AppWindow, settings: &Settings) {
    let Some(placement) = settings.window.filter(|_| settings.remember_window) else {
        return;
    };
    if (200..=16_000).contains(&placement.width) && (200..=16_000).contains(&placement.height) {
        ui.window().set_size(PhysicalSize::new(placement.width, placement.height));
        // A monitor that is no longer connected must not leave the window off screen.
        if shell::point_on_screen(placement.x + 80, placement.y + 20) {
            ui.window().set_position(PhysicalPosition::new(placement.x, placement.y));
        }
    }
}

fn page_index(page: &AppPage) -> i32 {
    match page {
        AppPage::Convert => 0,
        AppPage::Tools => 1,
        AppPage::History => 2,
        AppPage::Settings => 3,
    }
}

fn page_from_index(index: i32) -> AppPage {
    match index {
        1 => AppPage::Tools,
        2 => AppPage::History,
        3 => AppPage::Settings,
        _ => AppPage::Convert,
    }
}

/// Mirrors the stored settings into the General and About tabs.
pub fn show(ui: &AppWindow, settings: &Settings) {
    let general = ui.global::<General>();
    general.set_startup_page(settings.startup_page as i32);
    general.set_notify_finished(settings.notify_when_finished);
    general.set_remember_window(settings.remember_window);
    general.set_start_with_windows(settings.start_with_windows);
    general.set_tray_icon(settings.tray_icon);
    general.set_auto_update_check(settings.check_updates);
}

fn update_settings(
    ui: &AppWindow,
    state: &SharedSettings,
    change: impl FnOnce(&mut Settings),
) -> bool {
    let mut candidate = state.borrow().clone();
    change(&mut candidate);
    settings::commit(ui, state, candidate)
}

fn tool_version(path: PathBuf, arguments: &[&str]) -> Option<String> {
    let mut command = std::process::Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let output = command.args(arguments).output().ok()?;
    String::from_utf8_lossy(&output.stdout).lines().next().map(str::to_owned)
}

fn parse_ffmpeg_version(line: &str) -> Option<String> {
    let token = line.split_whitespace().nth(2)?;
    Some(if token.starts_with(|c: char| c.is_ascii_digit()) {
        token.split('-').next().unwrap_or(token).to_owned()
    } else {
        token.to_owned()
    })
}

fn load_tool_versions(ui: &AppWindow) {
    let weak = ui.as_weak();
    let _ = std::thread::Builder::new().name("tool-versions".into()).spawn(move || {
        let tools = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|folder| folder.join("tools")));
        let ffmpeg = tools
            .as_ref()
            .and_then(|folder| tool_version(folder.join("ffmpeg/ffmpeg.exe"), &["-version"]))
            .and_then(|line| parse_ffmpeg_version(&line))
            .map_or_else(|| "Not found".to_owned(), |version| format!("FFmpeg {version}"));
        let exiftool = tools
            .as_ref()
            .and_then(|folder| tool_version(folder.join("exiftool/exiftool.exe"), &["-ver"]))
            .map_or_else(|| "Not found".to_owned(), |version| format!("ExifTool {}", version.trim()));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let general = ui.global::<General>();
            general.set_ffmpeg_version(ffmpeg.into());
            general.set_exiftool_version(exiftool.into());
        });
    });
}

/// The version as users see it: a build number such as 26.12.2-1 is shown as 26.12.2.1.
fn display_version() -> String {
    env!("CARGO_PKG_VERSION").replace('-', ".")
}

fn check_for_updates(ui: &AppWindow, release: &Arc<Mutex<Option<String>>>, manual: bool) {
    let general = ui.global::<General>();
    if general.get_update_checking() {
        return;
    }
    general.set_update_checking(true);
    if manual {
        general.set_update_status("Checking for updates…".into());
    }
    let weak = ui.as_weak();
    let release = Arc::clone(release);
    let spawned = std::thread::Builder::new().name("update-check".into()).spawn(move || {
        let result = update::check(env!("CARGO_PKG_VERSION"));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let general = ui.global::<General>();
            general.set_update_checking(false);
            match result {
                Ok(Some(found)) => {
                    general.set_update_status(format!("Version {} is available", found.version).into());
                    general.set_update_found(true);
                    *PENDING_ASSET.lock().expect("update lock poisoned") = found.asset.clone();
                    show_update_dialog(&ui, &found.version, &found.notes);
                    *release.lock().expect("release lock poisoned") = Some(found.url);
                }
                Ok(None) => general.set_update_status(
                    format!("You are up to date (version {})", display_version()).into(),
                ),
                Err(error) if manual => general.set_update_status(error.into()),
                Err(_) => general.set_update_status("The last automatic check did not finish".into()),
            }
        });
    });
    if spawned.is_err() {
        general.set_update_checking(false);
    }
}

fn open_licenses(ui: &AppWindow) {
    let Some(directory) = settings::data_directory() else {
        show_message(ui, "Open-source licenses", "The data folder is unavailable.", true);
        return;
    };
    let text = format!(
        "FilEx {}\n\nFFmpeg and ExifTool come with their own license files in the tools folder next to FilEx.exe.\n\n{}",
        display_version(),
        include_str!("../licenses/THIRDPARTY.md"),
    );
    let path = directory.join("Open-source-licenses.txt");
    let result = std::fs::create_dir_all(&directory)
        .and_then(|()| std::fs::write(&path, text))
        .and_then(|()| history_ui::open(&path));
    if let Err(error) = result {
        show_message(ui, "Open-source licenses", &error.to_string(), true);
    }
}

fn open_data_folder(ui: &AppWindow) {
    let result = settings::data_directory().ok_or_else(|| std::io::Error::other("The data folder is unavailable."))
        .and_then(|directory| std::fs::create_dir_all(&directory).map(|()| directory))
        .and_then(|directory| history_ui::open(&directory));
    if let Err(error) = result {
        show_message(ui, "Data folder", &error.to_string(), true);
    }
}

static PENDING_ASSET: Mutex<Option<update::Asset>> = Mutex::new(None);
static UPDATE_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Opens the update dialog unless another dialog is open or the window sits in the tray.
fn show_update_dialog(ui: &AppWindow, version: &str, notes: &str) {
    if ui.get_notice_open() || ui.get_hidden_to_tray() {
        return;
    }
    capture_notice_backdrop(ui);
    ui.set_update_version(version.into());
    ui.set_update_notes(notes.into());
    ui.invoke_open_update_notice();
}

fn open_link(ui: &AppWindow, url: &str) {
    if let Err(error) = history_ui::open(std::path::Path::new(url)) {
        show_message(ui, "Could not open the link", &error.to_string(), true);
    }
}

/// Wires the General and About tabs. Returns whether the window should start hidden.
pub fn connect(ui: &AppWindow, state: &SharedSettings, tray_start: bool) -> bool {
    CONTEXT.with(|context| *context.borrow_mut() = Some((ui.as_weak(), Rc::clone(state))));
    let prefs = state.borrow().clone();
    let general = ui.global::<General>();
    general.set_version(display_version().into());
    general.set_repository_available(update::repository_url().is_some());
    update::clean_up();
    general.set_update_status(
        if update::repository_url().is_some() {
            "Not checked yet"
        } else {
            "Update checks start once FilEx is published on GitHub"
        }
        .into(),
    );
    load_tool_versions(ui);

    ui.set_active_page(page_from_index(match prefs.startup_page {
        StartupPage::Convert => 0,
        StartupPage::Tools => 1,
        StartupPage::History => 2,
        StartupPage::Last => i32::from(prefs.last_page),
    }));
    restore_placement(ui, &prefs);

    // Keep the startup entry pointing at the executable that is running now.
    if prefs.start_with_windows {
        let _ = shell::set_autostart(true);
    }
    shell::start(dispatch);
    shell::set_icon_visible(prefs.tray_icon);

    let weak = ui.as_weak();
    let preferences = Rc::clone(state);
    ui.on_page_changed(move |index| {
        let _ = &weak;
        let remembered = preferences.borrow().startup_page == StartupPage::Last
            && i32::from(preferences.borrow().last_page) != index;
        if remembered {
            settings::store(&preferences, |settings| settings.last_page = index as u8);
        }
    });

    let weak = ui.as_weak();
    let preferences = Rc::clone(state);
    ui.window().on_close_requested(move || {
        let Some(ui) = weak.upgrade() else {
            return slint::CloseRequestResponse::HideWindow;
        };
        let to_tray = {
            let settings = preferences.borrow();
            settings.tray_icon
        };
        if to_tray {
            hide_window(&ui, &preferences);
            slint::CloseRequestResponse::KeepWindowShown
        } else {
            save_placement(&ui, &preferences);
            slint::CloseRequestResponse::HideWindow
        }
    });
    let weak = ui.as_weak();
    ui.on_close_window(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
        }
    });

    let general = ui.global::<General>();
    let weak = ui.as_weak();
    let preferences = Rc::clone(state);
    general.on_change_startup_page(move |index| {
        if let Some(ui) = weak.upgrade() {
            let page = match index {
                1 => StartupPage::Tools,
                2 => StartupPage::History,
                3 => StartupPage::Last,
                _ => StartupPage::Convert,
            };
            let current = page_index(&ui.get_active_page()) as u8;
            update_settings(&ui, &preferences, |settings| {
                settings.startup_page = page;
                settings.last_page = current;
            });
        }
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(state);
    general.on_change_notify_finished(move |checked| {
        if let Some(ui) = weak.upgrade() {
            update_settings(&ui, &preferences, |settings| settings.notify_when_finished = checked);
        }
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(state);
    general.on_change_remember_window(move |checked| {
        if let Some(ui) = weak.upgrade() {
            update_settings(&ui, &preferences, |settings| {
                settings.remember_window = checked;
                if !checked {
                    settings.window = None;
                }
            });
        }
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(state);
    general.on_change_start_with_windows(move |checked| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        match shell::set_autostart(checked) {
            Ok(()) => {
                update_settings(&ui, &preferences, |settings| settings.start_with_windows = checked);
            }
            Err(error) => {
                show_message(&ui, "Start with Windows", &error.to_string(), true);
                show(&ui, &preferences.borrow());
            }
        }
    });
    let weak = ui.as_weak();
    let preferences = Rc::clone(state);
    general.on_change_tray_icon(move |checked| {
        if let Some(ui) = weak.upgrade()
            && update_settings(&ui, &preferences, |settings| settings.tray_icon = checked)
        {
            shell::set_icon_visible(checked);
        }
    });

    let release = Arc::new(Mutex::new(None::<String>));
    let weak = ui.as_weak();
    let preferences = Rc::clone(state);
    general.on_change_auto_update_check(move |checked| {
        if let Some(ui) = weak.upgrade() {
            update_settings(&ui, &preferences, |settings| settings.check_updates = checked);
        }
    });
    let weak = ui.as_weak();
    let found = Arc::clone(&release);
    general.on_check_updates_now(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let url = found.lock().expect("release lock poisoned").clone();
        match url {
            Some(url) => open_link(&ui, &url),
            None => check_for_updates(&ui, &found, true),
        }
    });
    let weak = ui.as_weak();
    let found = Arc::clone(&release);
    ui.on_install_update(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let asset = PENDING_ASSET.lock().expect("update lock poisoned").clone();
        let Some(asset) = asset else {
            // No setup with a checksum in the release: send the user to the release page.
            let url = found.lock().expect("release lock poisoned").clone();
            if let Some(url) = url.or_else(|| update::repository_url().map(|url| format!("{url}/releases"))) {
                open_link(&ui, &url);
            }
            ui.invoke_close_update_notice();
            return;
        };
        if ui.get_update_busy() {
            return;
        }
        ui.set_update_error("".into());
        ui.set_update_progress(0);
        ui.set_update_busy(true);
        UPDATE_CANCEL.store(false, std::sync::atomic::Ordering::Relaxed);
        let weak = ui.as_weak();
        let spawned = std::thread::Builder::new().name("update-install".into()).spawn(move || {
            let report = weak.clone();
            let result = update::download(&asset, &UPDATE_CANCEL, |percent| {
                let _ = report.upgrade_in_event_loop(move |ui| ui.set_update_progress(i32::from(percent)));
            });
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let result = result.and_then(|setup| update::install(&setup));
                match result {
                    // The setup closes FilEx itself; leaving now frees the files it replaces.
                    Ok(()) => {
                        let _ = slint::quit_event_loop();
                    }
                    Err(error) => {
                        ui.set_update_busy(false);
                        if error != "Cancelled" {
                            ui.set_update_error(error.into());
                        }
                    }
                }
            });
        });
        if spawned.is_err() {
            ui.set_update_busy(false);
            ui.set_update_error("Could not start the update.".into());
        }
    });
    ui.on_cancel_update(|| UPDATE_CANCEL.store(true, std::sync::atomic::Ordering::Relaxed));
    let weak = ui.as_weak();
    general.on_open_licenses(move || {
        if let Some(ui) = weak.upgrade() {
            open_licenses(&ui);
        }
    });
    let weak = ui.as_weak();
    general.on_open_data_folder(move || {
        if let Some(ui) = weak.upgrade() {
            open_data_folder(&ui);
        }
    });
    let weak = ui.as_weak();
    general.on_open_repository(move || {
        if let (Some(ui), Some(url)) = (weak.upgrade(), update::repository_url()) {
            open_link(&ui, &url);
        }
    });
    if prefs.check_updates && update::repository_url().is_some() {
        check_for_updates(ui, &release, false);
    }

    tray_start && prefs.tray_icon
}

use std::rc::Rc;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_versions_drop_the_build_suffix() {
        assert_eq!(
            parse_ffmpeg_version("ffmpeg version 7.1.1-essentials_build-www.gyan.dev Copyright (c) 2000-2025"),
            Some("7.1.1".into())
        );
        assert_eq!(
            parse_ffmpeg_version("ffmpeg version N-118000-gabcdef Copyright"),
            Some("N-118000-gabcdef".into())
        );
    }
}
