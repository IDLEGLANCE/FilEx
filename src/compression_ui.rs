use crate::compression::{INPUT_EXTENSIONS, Pixels, Preview, Source, frame_duration, texture};
use crate::history;
use crate::image_tools::{self, Edits};
use crate::settings::SharedSettings;
use crate::{AppPage, AppWindow, Appearance};
use crate::{compression_links, file_selection::format_size};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) enum Intake {
    Paths(Vec<PathBuf>),
    Link(String),
}

pub(crate) type Import = Rc<dyn Fn(&AppWindow, Intake)>;
struct FramePair {
    index: usize,
    original: Pixels,
    compressed: Option<Pixels>,
}

pub(crate) struct CompressionSession {
    pub import: Import,
    _timer: Timer,
    state: Rc<RefCell<State>>,
}

impl Drop for CompressionSession {
    fn drop(&mut self) {
        let mut state = self.state.borrow_mut();
        state.stop.store(true, Ordering::Relaxed);
        state.player = None;
        if let Some(worker) = state.worker.take() {
            let _ = worker.join();
        }
    }
}

enum Event {
    Loaded(Result<Arc<Source>, String>),
    Preview(Result<Arc<Preview>, String>),
    Saved(Result<PathBuf, String>),
}

struct State {
    source: Option<Arc<Source>>,
    preview: Option<Arc<Preview>>,
    edits: Edits,
    worker: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    player: Option<Player>,
    animation_frame: usize,
    pending_animation_preview: bool,
    next_preview: Option<Instant>,
    present_after: Option<Instant>,
    completed: Option<Event>,
    events: mpsc::Sender<Event>,
}


struct Player {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    frames: Arc<Mutex<Option<FramePair>>>,
    worker: JoinHandle<()>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.worker.thread().unpark();
    }
}

impl Player {
    fn start(
        source: Arc<Source>,
        preview: Option<Arc<Preview>>,
        start_frame: usize,
        paused: bool,
    ) -> Option<Self> {
        if !source.is_animated() {
            return None;
        }
        Self::spawn(source, preview, start_frame, paused)
    }

    fn spawn(
        source: Arc<Source>,
        preview: Option<Arc<Preview>>,
        start_frame: usize,
        paused: bool,
    ) -> Option<Self> {
        let player = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&player);
        let paused = Arc::new(AtomicBool::new(paused));
        let playback_paused = Arc::clone(&paused);
        let frames = Arc::<Mutex<Option<FramePair>>>::default();
        let mailbox = Arc::clone(&frames);
        let worker = thread::Builder::new()
            .name("animation-preview".into())
            .spawn(move || {
                let mut deadline = Instant::now();
                let mut first_frame = true;
                while !stop.load(Ordering::Relaxed) {
                    let primary = source.animation_frames();
                    let paired_preview = preview.as_deref();
                    let Ok(primary) = primary else {
                        break;
                    };
                    let mut compressed = match paired_preview {
                        Some(preview) => match preview.animation_frames() {
                            Ok(frames) => Some(frames),
                            Err(_) => break,
                        },
                        None => None,
                    };
                    let mut played = false;
                    for (index, frame) in primary.enumerate() {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let Ok(frame) = frame else {
                            return;
                        };
                        let paired = compressed
                            .as_mut()
                            .and_then(Iterator::next)
                            .and_then(Result::ok);
                        if paired_preview.is_some() && paired.is_none() {
                            return;
                        }
                        if first_frame {
                            // A new comparison can open at the current frame while paused.
                            if index < start_frame {
                                continue;
                            }
                            first_frame = false;
                            deadline = Instant::now();
                        } else {
                            let Some(next) = wait_for_frame(deadline, &playback_paused, &stop)
                            else {
                                return;
                            };
                            deadline = next;
                        }
                        let original = texture(frame.buffer());
                        let compressed = paired.as_ref().map(|frame| texture(frame.buffer()));
                        *mailbox.lock().expect("animation frame lock") = Some(FramePair {
                            index,
                            original,
                            compressed,
                        });
                        played = true;
                        deadline = deadline.max(Instant::now() - Duration::from_millis(20))
                            + frame_duration(&frame);
                    }
                    if !played {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            stop: player,
            paused,
            frames,
            worker,
        })
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
        self.worker.thread().unpark();
    }

    fn frame_for_display(&self, paused: bool, current_index: usize) -> Option<FramePair> {
        let mut slot = self.frames.lock().expect("animation frame lock");
        if paused
            && slot
                .as_ref()
                .is_some_and(|frame| frame.index != current_index)
        {
            return None;
        }
        slot.take()
    }
}

fn wait_for_frame(
    mut deadline: Instant,
    paused: &AtomicBool,
    stop: &AtomicBool,
) -> Option<Instant> {
    while !stop.load(Ordering::Relaxed) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if paused.load(Ordering::Relaxed) {
            while paused.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                thread::park();
            }
            deadline = Instant::now() + remaining;
        } else if remaining.is_zero() {
            return Some(deadline);
        } else {
            thread::park_timeout(remaining);
        }
    }
    None
}

fn visible(ui: &AppWindow) -> bool {
    ui.get_active_page() == AppPage::Tools && ui.get_tools_section() == 0
}

fn start_player(ui: &AppWindow, state: &mut State) {
    if ui.get_compression_visible() && state.player.is_none() {
        let paused = ui.get_compression_playback_paused();
        state.player = state.source.as_ref().and_then(|source| {
            Player::start(
                Arc::clone(source),
                state.preview.clone(),
                state.animation_frame,
                paused,
            )
        });
    }
}

fn describe_difference(before: u64, after: u64) -> String {
    let reduction = ((before as f64 - after as f64) / before.max(1) as f64 * 100.0).round();
    match reduction {
        n if n > 0.0 => format!("{n:.0}% Smaller"),
        n if n < 0.0 => format!("{:.0}% Larger", -n),
        _ => "About the Same Size".into(),
    }
}

fn launch(state: &mut State, name: &str, task: impl FnOnce() -> Event + Send + 'static) -> bool {
    debug_assert!(state.worker.is_none());
    let sender = state.events.clone();
    match thread::Builder::new().name(name.into()).spawn(move || {
        let _ = sender.send(task());
    }) {
        Ok(worker) => {
            state.worker = Some(worker);
            true
        }
        Err(_) => false,
    }
}

fn import(ui: &AppWindow, state: &mut State, input: Intake) {
    if state.worker.is_some() || !visible(ui) || ui.get_notice_open() || ui.get_dialog_open() {
        return;
    }
    if matches!(&input, Intake::Paths(paths) if paths.len() != 1) {
        ui.set_compression_message("Choose one image or animation for the comparison.".into());
        return;
    }
    ui.set_compression_message("".into());
    ui.set_compression_loading(true);
    let stop = Arc::clone(&state.stop);
    if !launch(state, "compression-import", move || {
        let opened = match input {
            Intake::Paths(mut paths) => {
                compression_links::load_path(&paths.pop().expect("one path"), &stop)
            }
            Intake::Link(link) => compression_links::load_link(&link, &stop),
        };
        Event::Loaded(opened.map(Arc::new).map_err(|error| error.to_string()))
    }) {
        ui.set_compression_loading(false);
        ui.set_compression_message("Could not start opening the file.".into());
    }
}

fn clear_comparison(ui: &AppWindow, state: &mut State) {
    state.player = None;
    state.animation_frame = 0;
    state.pending_animation_preview = false;
    state.preview = None;
    state.edits = Edits::default();
    state.next_preview = None;
    state.source = None;
    ui.set_compression_has_source(false);
    ui.set_compression_is_animated(false);
    ui.set_compression_playback_paused(false);
    ui.set_compression_edits_current(false);
    ui.set_compression_quality(100);
    ui.set_compression_tool_options(image_tools::defaults());
    ui.set_compression_message("".into());
}

fn reset_comparison_display(ui: &AppWindow) {
    ui.set_compression_original(Image::default());
    ui.set_compression_result(Image::default());
    ui.set_compression_result_has_cutout(false);
    ui.set_compression_has_result(false);
    ui.set_compression_name("".into());
    ui.set_compression_source_size("".into());
    ui.set_compression_result_size("".into());
    ui.set_compression_size_difference("".into());
    ui.set_compression_zoom(1.0);
    ui.set_compression_pan_x(0.5);
    ui.set_compression_pan_y(0.5);
}

fn start_preview(ui: &AppWindow, state: &mut State) {
    let Some(source) = state.source.clone() else {
        return;
    };
    if state.worker.is_some() || state.pending_animation_preview {
        return;
    }
    let quality = ui.get_compression_quality() as u8;
    state.next_preview = None;
    if state
        .preview
        .as_ref()
        .is_some_and(|preview| preview.quality == quality && preview.edits == state.edits)
    {
        ui.set_compression_busy(false);
        return;
    }
    let stop = Arc::clone(&state.stop);
    let edits = state.edits.clone();
    state.present_after = (state.preview.is_none()
        && ui.global::<Appearance>().get_motion_enabled()
        && ui.global::<Appearance>().get_glass_enabled())
    .then(|| Instant::now() + Duration::from_millis(940));
    ui.set_compression_busy(true);
    ui.set_compression_message("".into());
    if !launch(state, "compression-preview", move || {
        Event::Preview(
            source
                .compress(quality, edits, &stop)
                .map(Arc::new)
                .map_err(|error| error.to_string()),
        )
    }) {
        ui.set_compression_busy(false);
        ui.set_compression_message("Could not start calculating the preview.".into());
    }
}

fn finish(ui: &AppWindow, state: &mut State, event: Event) {
    if let Some(worker) = state.worker.take() {
        let _ = worker.join();
    }
    state.present_after = None;
    match event {
        Event::Loaded(result) => {
            ui.set_compression_loading(false);
            match result {
                Ok(source) => {
                    clear_comparison(ui, state);
                    reset_comparison_display(ui);
                    ui.set_compression_original(Image::from_rgba8(source.original.clone()));
                    ui.set_compression_name(source.name.to_string_lossy().as_ref().into());
                    ui.set_compression_source_size(format_size(source.bytes).into());
                    ui.set_compression_is_animated(source.is_animated());
                    state.source = Some(source);
                    ui.set_compression_has_source(true);
                    start_player(ui, state);
                }
                Err(error) => ui.set_compression_message(error.into()),
            }
        }
        Event::Preview(result) => match result {
            Ok(preview)
                if preview.quality == ui.get_compression_quality() as u8
                    && preview.edits == state.edits =>
            {
                state.preview = Some(preview);
                state.next_preview = None;
                if ui.get_compression_is_animated() {
                    state.player = None;
                    state.pending_animation_preview = true;
                    start_player(ui, state);
                } else {
                    let preview = state.preview.as_ref().expect("completed preview");
                    ui.set_compression_result(Image::from_rgba8(preview.image.clone()));
                    show_preview_details(ui, state);
                }
            }
            Ok(_) => {
                ui.set_compression_busy(false);
                state.next_preview.get_or_insert_with(Instant::now);
            }
            Err(error) => {
                ui.set_compression_busy(false);
                ui.set_compression_message(error.into());
            }
        },
        Event::Saved(result) => {
            ui.set_compression_saving(false);
            match result {
                Ok(path) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    ui.set_compression_message(format!("Saved {name}").into());
                }
                Err(error) => ui.set_compression_message(error.into()),
            }
        }
    }
}

fn show_preview_details(ui: &AppWindow, state: &mut State) {
    let source = state.source.as_ref().expect("preview has a source");
    let preview = state.preview.as_ref().expect("completed preview");
    ui.set_compression_result_size(format_size(preview.bytes).into());
    ui.set_compression_size_difference(describe_difference(source.bytes, preview.bytes).into());
    ui.set_compression_result_quality(i32::from(preview.quality));
    ui.set_compression_edits_current(preview.edits == state.edits);
    ui.set_compression_result_has_cutout(preview.edits.removes_background());
    ui.set_compression_has_result(true);
    ui.set_compression_busy(false);
    state.pending_animation_preview = false;
}

pub(crate) fn connect(ui: &AppWindow, settings: SharedSettings) -> CompressionSession {
    let (events, receiver) = mpsc::channel();
    let state = Rc::new(RefCell::new(State {
        source: None,
        preview: None,
        edits: Edits::default(),
        worker: None,
        stop: Arc::default(),
        player: None,
        animation_frame: 0,
        pending_animation_preview: false,
        next_preview: None,
        present_after: None,
        completed: None,
        events,
    }));
    let import: Import = {
        let state = Rc::clone(&state);
        Rc::new(move |ui, input| import(ui, &mut state.borrow_mut(), input))
    };
    ui.set_compression_tool_options(image_tools::defaults());
    ui.set_compression_tool_fonts(ModelRc::new(VecModel::from(image_tools::font_families())));
    let mut tile = Pixels::new(16, 16);
    for (index, pixel) in tile.make_mut_slice().iter_mut().enumerate() {
        let value = if (index / 128 + index % 16 / 8).is_multiple_of(2) {
            50
        } else {
            77
        };
        *pixel = Rgba8Pixel::new(value, value, value, 255);
    }
    ui.set_compression_transparency_grid(Image::from_rgba8(tile));
    ui.on_compression_tool_swatch(|color| image_tools::color_swatch(color.as_str()));
    ui.on_compression_read_color(|color| image_tools::read_color(color.as_str()));
    ui.on_compression_format_color(image_tools::format_color);
    let weak = ui.as_weak();
    let actions = Rc::clone(&state);
    ui.on_compression_apply_tools(move |options| {
        let Some(ui) = weak.upgrade() else {
            return "The tool is unavailable.".into();
        };
        let mut state = actions.borrow_mut();
        if state.source.is_none() {
            return "Choose an image or GIF first.".into();
        }
        let edits = match Edits::from_options(&options) {
            Ok(edits) => edits,
            Err(error) => return error.to_string().into(),
        };
        let quality = if options.compress {
            options.quality.clamp(1, 100)
        } else {
            100
        };
        let quality_changed = ui.get_compression_quality() != quality;
        ui.set_compression_quality(quality);
        ui.set_compression_tool_options(options);
        if state.edits != edits || quality_changed {
            state.edits = edits;
            let current = state
                .preview
                .as_ref()
                .is_some_and(|preview| preview.edits == state.edits);
            ui.set_compression_edits_current(current);
            if ui.get_compression_has_result() || ui.get_compression_busy() {
                state.next_preview = Some(Instant::now());
            }
        }
        "".into()
    });
    let weak = ui.as_weak();
    let open = Rc::clone(&import);
    ui.on_compression_drop(move |data| {
        if let Some(ui) = weak.upgrade() {
            if let Ok(paths) = data.file_paths() {
                open(&ui, Intake::Paths(paths.map(PathBuf::from).collect()));
            } else if let Ok(link) = data.plain_text() {
                open(&ui, Intake::Link(link.to_string()));
            }
        }
    });
    ui.on_compression_can_drop(|data| data.has_file_paths() || data.has_plain_text());
    let weak = ui.as_weak();
    let open = Rc::clone(&import);
    ui.on_compression_link(move |link| {
        if let Some(ui) = weak.upgrade() {
            open(&ui, Intake::Link(link.to_string()));
        }
    });
    let weak = ui.as_weak();
    let actions = Rc::clone(&state);
    ui.on_compression_remove(move || {
        if let Some(ui) = weak.upgrade() {
            let mut state = actions.borrow_mut();
            if state.worker.is_none() && !ui.get_dialog_open() {
                clear_comparison(&ui, &mut state);
                reset_comparison_display(&ui);
            }
        }
    });
    let weak = ui.as_weak();
    let open = Rc::clone(&import);
    ui.on_compression_browse(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if !visible(&ui)
            || ui.get_dialog_open()
            || ui.get_compression_busy()
            || ui.get_compression_loading()
            || ui.get_compression_saving()
            || ui.get_notice_open()
        {
            return;
        }
        ui.set_dialog_open(true);
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Choose an image or GIF")
            .add_filter("Images and GIFs", INPUT_EXTENSIONS)
            .add_filter("Internet shortcuts", &["url"])
            .set_parent(&ui.window().window_handle());
        let weak = ui.as_weak();
        let open = Rc::clone(&open);
        if let Err(error) = slint::spawn_local(async move {
            let picked = dialog.pick_file().await;
            if let Some(ui) = weak.upgrade() {
                ui.set_dialog_open(false);
                if let Some(file) = picked {
                    open(&ui, Intake::Paths(vec![file.path().to_owned()]));
                }
            }
        }) {
            ui.set_dialog_open(false);
            ui.set_compression_message(error.to_string().into());
        }
    });
    let weak = ui.as_weak();
    let actions = Rc::clone(&state);
    ui.on_compression_preview(move || {
        if let Some(ui) = weak.upgrade() {
            start_preview(&ui, &mut actions.borrow_mut());
        }
    });
    let weak = ui.as_weak();
    let actions = Rc::clone(&state);
    ui.on_compression_toggle_playback(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if !ui.get_compression_is_animated() || ui.get_dialog_open() || ui.get_notice_open() {
            return;
        }
        let paused = !ui.get_compression_playback_paused();
        ui.set_compression_playback_paused(paused);
        let state = actions.borrow();
        if let Some(player) = &state.player {
            player.set_paused(paused);
        }
    });
    let weak = ui.as_weak();
    let actions = Rc::clone(&state);
    ui.on_compression_adjust(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let mut state = actions.borrow_mut();
        if ui.get_compression_has_result() || ui.get_compression_busy() {
            state.next_preview = Some(Instant::now() + Duration::from_millis(220));
        }
    });
    let weak = ui.as_weak();
    let actions = Rc::clone(&state);
    ui.on_compression_save(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let mut state = actions.borrow_mut();
        let (Some(source), Some(preview)) = (state.source.clone(), state.preview.clone()) else {
            return;
        };
        if state.worker.is_some()
            || state.pending_animation_preview
            || preview.quality != ui.get_compression_quality() as u8
            || preview.edits != state.edits
        {
            return;
        }
        let settings = settings.borrow().clone();
        let reveal = settings.open_output_folder;
        ui.set_compression_saving(true);
        ui.set_compression_message("".into());
        let keep_history = settings.keep_history;
        let mut detail = Vec::new();
        if preview.quality < 100 {
            detail.push(format!("Quality {}", preview.quality));
        }
        detail.extend(preview.edits.summary());
        let detail = if detail.is_empty() {
            "Highest quality".to_owned()
        } else {
            detail.join(", ")
        };
        if !launch(&mut state, "compression-save", move || {
            let result = preview
                .save_copy(&source, settings)
                .map_err(|error| error.to_string());
            let origin = source
                .local_path()
                .map_or_else(|| PathBuf::from(&source.name), std::path::Path::to_owned);
            let mut entry = match &result {
                Ok(saved) => {
                    history::Entry::new(history::Tool::Compress, history::Status::Done, &origin)
                        .with_output(saved)
                        .with_detail(detail)
                }
                Err(error) => {
                    history::Entry::new(history::Tool::Compress, history::Status::Failed, &origin)
                        .with_detail(error.chars().take(200).collect::<String>())
                }
            };
            entry.source_bytes = Some(source.bytes);
            history::record(keep_history, [entry]);
            Event::Saved(result.inspect(|saved| {
                if reveal {
                    // Reuse an open Explorer window on the source folder, else open the output folder.
                    let origin = source.local_path().unwrap_or(saved.as_path());
                    let _ = crate::output_folder::reveal_completed([(origin, saved.as_path())]);
                }
            }))
        }) {
            ui.set_compression_saving(false);
            ui.set_compression_message("Could not start saving the copy.".into());
        }
    });
    ui.on_compression_wave(crate::glass::preview_wave);
    ui.on_compression_soften(crate::glass::preview_blur);

    let timer = Timer::default();
    let weak = ui.as_weak();
    let update = Rc::clone(&state);
    timer.start(TimerMode::Repeated, Duration::from_millis(20), move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let mut state = update.borrow_mut();
        if let Ok(event) = receiver.try_recv() {
            if matches!(event, Event::Preview(Ok(_))) {
                state.completed = Some(event);
            } else {
                finish(&ui, &mut state, event);
            }
        }
        if state.present_after.is_none_or(|at| Instant::now() >= at)
            && let Some(event) = state.completed.take()
        {
            finish(&ui, &mut state, event);
        }
        if state.worker.is_none()
            && !state.pending_animation_preview
            && state.next_preview.is_some_and(|at| Instant::now() >= at)
        {
            start_preview(&ui, &mut state);
        }
        if !ui.get_compression_visible() {
            state.player = None;
            return;
        }
        if state.player.is_none() {
            start_player(&ui, &mut state);
        }
        let paused = ui.get_compression_playback_paused();
        if let Some(frame) = state
            .player
            .as_ref()
            .and_then(|player| player.frame_for_display(paused, state.animation_frame))
        {
            state.animation_frame = frame.index;
            ui.set_compression_original(Image::from_rgba8(frame.original));
            if let Some(compressed) = frame.compressed {
                ui.set_compression_result(Image::from_rgba8(compressed));
                if state.pending_animation_preview {
                    show_preview_details(&ui, &mut state);
                }
            }
        }
        if state.pending_animation_preview
            && state
                .player
                .as_ref()
                .is_none_or(|player| player.worker.is_finished())
        {
            // If playback cannot start, retain the first-frame comparison.
            let source = state
                .source
                .as_ref()
                .expect("animation preview has a source");
            let preview = state.preview.as_ref().expect("completed animation preview");
            ui.set_compression_original(Image::from_rgba8(source.original.clone()));
            ui.set_compression_result(Image::from_rgba8(preview.image.clone()));
            state.animation_frame = 0;
            show_preview_details(&ui, &mut state);
        }
    });
    CompressionSession {
        import,
        _timer: timer,
        state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next_frame(player: &Player, paused: bool, current_index: usize) -> FramePair {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(frame) = player.frame_for_display(paused, current_index) {
                return frame;
            }
            assert!(Instant::now() < deadline, "animation frame did not arrive");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn paused_comparison_starts_on_matching_frame_and_resumes_from_there() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("playback.gif");
        let colors = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
        {
            let file = std::fs::File::create(&path).unwrap();
            let mut gif = gif::Encoder::new(file, 8, 8, &colors).unwrap();
            for index in 0..4 {
                let mut frame = gif::Frame::from_indexed_pixels(8, 8, [index; 64], None);
                frame.delay = 18;
                gif.write_frame(&frame).unwrap();
            }
        }
        check_paused_comparison(&path);
        let path = directory.path().join("playback.webp");
        let mut webp = crate::webp_animation::Encoder::new(
            std::fs::File::create(&path).unwrap(),
            8,
            8,
            0,
            None,
        )
        .unwrap();
        for &[red, green, blue] in colors.as_chunks::<3>().0 {
            let frame = image::RgbaImage::from_pixel(8, 8, image::Rgba([red, green, blue, 255]));
            webp.frame(&frame, 0, 0, 180, 100).unwrap();
        }
        webp.finish().unwrap();
        check_paused_comparison(&path);
    }

    fn check_paused_comparison(path: &std::path::Path) {
        let source = Arc::new(Source::load(path).unwrap());
        let preview = Arc::new(
            source
                .compress(100, Edits::default(), &AtomicBool::new(false))
                .unwrap(),
        );
        let player = Player::start(source, Some(preview), 2, true).unwrap();
        let frame = next_frame(&player, true, 2);
        assert_eq!(frame.index, 2);
        assert_eq!(frame.original.as_slice()[0].b, 255);
        assert_eq!(frame.compressed.unwrap().as_slice()[0].b, 255);
        thread::sleep(Duration::from_millis(230));
        assert!(player.frames.lock().unwrap().is_none());
        player.set_paused(false);
        let frame = next_frame(&player, false, 2);
        assert_eq!(frame.index, 3);
        assert_eq!(frame.original.as_slice()[0].r, 255);
        assert_eq!(frame.compressed.unwrap().as_slice()[0].r, 255);
    }
}
