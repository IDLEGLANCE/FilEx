use crate::{AppPage, AppWindow, GlassScene, Selection, compression_ui, import_files, metadata_ui};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub(crate) fn ready(ui: &AppWindow) -> bool {
    !ui.get_dialog_open()
        && !ui.get_notice_open()
        && !ui.get_compression_tools_open()
        && if ui.get_active_page() == AppPage::Tools {
            if ui.get_tools_section() == 1 {
                metadata_ui::ready(ui)
            } else {
                !ui.get_compression_busy()
                    && !ui.get_compression_loading()
                    && !ui.get_compression_saving()
            }
        } else {
            !ui.get_converting()
        }
}

/// Slint 1.19's winit backend does not forward native file events to DropArea.
/// Keep this adapter small and feed the same import pipeline used by the dialog.
pub fn connect(
    ui: &AppWindow,
    selection: Selection,
    tools_import: compression_ui::Import,
) -> Result<(), slint::PlatformError> {
    #[cfg(windows)]
    {
        let selection = Arc::clone(&selection);
        let tools_import = Rc::clone(&tools_import);
        let weak = ui.as_weak();
        slint::spawn_local(async move {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let window = match ui.window().winit_window().await {
                Ok(window) => window,
                Err(error) => {
                    ui.set_compression_message(
                        format!("Could not enable link drops: {error}").into(),
                    );
                    return;
                }
            };
            let receive: compression_ui::Import = Rc::new(move |ui, input| {
                if !ready(ui) {
                    return;
                }
                if ui.get_active_page() == AppPage::Tools {
                    tools_import(ui, input);
                } else if let compression_ui::Intake::Paths(paths) = input {
                    ui.set_active_page(AppPage::Convert);
                    import_files(ui, &selection, paths);
                }
            });
            if let Err(error) = crate::windows_drop::install(&ui, &window, receive) {
                ui.set_compression_message(error.into());
            }
        })
        .map_err(|error| slint::PlatformError::Other(error.to_string()))?;
    }

    let weak = ui.as_weak();
    let pending = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
    let timer = Rc::new(Timer::default());
    ui.window().on_winit_window_event(move |_, event| {
        let Some(ui) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        let tools = ui.get_active_page() == AppPage::Tools;
        let ready = ready(&ui);
        match event {
            WindowEvent::Occluded(occluded) => {
                ui.global::<GlassScene>().set_window_occluded(*occluded)
            }
            WindowEvent::HoveredFile(_) if ready => ui.set_drag_hover(true),
            WindowEvent::HoveredFileCancelled => ui.set_drag_hover(false),
            WindowEvent::DroppedFile(path) if ready => {
                ui.set_drag_hover(false);
                pending.borrow_mut().push(path.clone());
                let weak = ui.as_weak();
                let pending = Rc::clone(&pending);
                let tools_import = Rc::clone(&tools_import);
                let tools_section = ui.get_tools_section();
                let selection = Arc::clone(&selection);
                let generation = selection
                    .lock()
                    .expect("file selection lock poisoned")
                    .generation();
                // Windows emits one event per file. Coalesce one drop into one job.
                timer.start(
                    TimerMode::SingleShot,
                    Duration::from_millis(40),
                    move || {
                        let paths = std::mem::take(&mut *pending.borrow_mut());
                        if tools {
                            if let Some(ui) = weak.upgrade()
                                && ui.get_active_page() == AppPage::Tools
                                && ui.get_tools_section() == tools_section
                            {
                                tools_import(&ui, compression_ui::Intake::Paths(paths));
                            }
                            return;
                        }
                        if selection
                            .lock()
                            .expect("file selection lock poisoned")
                            .generation()
                            != generation
                        {
                            return;
                        }
                        if let Some(ui) = weak.upgrade() {
                            ui.set_active_page(AppPage::Convert);
                            import_files(&ui, &selection, paths);
                        }
                    },
                );
            }
            _ => {}
        }
        EventResult::Propagate
    });
    Ok(())
}
