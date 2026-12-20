use crate::formats::{self, Format, InputKind, Media};
use crate::settings::CollisionPolicy;
use resvg::{tiny_skia, usvg};
use serde::Deserialize;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[derive(Clone)]
pub struct Engine {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

#[derive(Debug)]
pub enum ConversionError {
    Cancelled,
    Skipped,
    Failed(String),
}

impl From<std::io::Error> for ConversionError {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    command
}

fn media_input(process: &mut Command, input: &Path, demuxer: Option<&str>) {
    if let Some(demuxer) = demuxer {
        process.args(["-f", demuxer]);
    }
    process.arg("-i").arg(input);
}

#[derive(Deserialize)]
struct MediaInfo {
    streams: Vec<Stream>,
    format: Option<Container>,
    #[serde(skip)]
    input_demuxer: Option<&'static str>,
}

#[derive(Deserialize)]
struct Stream {
    index: u32,
    codec_name: Option<String>,
    codec_type: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    sample_rate: Option<String>,
    channels: Option<u32>,
    disposition: Option<Disposition>,
}

#[derive(Deserialize)]
struct Disposition {
    attached_pic: u8,
}

#[derive(Deserialize)]
struct Container {
    duration: Option<String>,
    format_name: Option<String>,
    tags: Option<ContainerTags>,
}

#[derive(Deserialize)]
struct ContainerTags {
    major_brand: Option<String>,
}

impl MediaInfo {
    fn kind(&self) -> InputKind {
        let audio = self.first("audio").is_some();
        if self.visual(false).is_some() {
            let image = self.format.as_ref().is_some_and(|format| {
                let name = format.format_name.as_deref().unwrap_or("");
                name.ends_with("_pipe")
                    || matches!(
                        name,
                        "image2" | "image2pipe" | "gif" | "apng" | "ico" | "avif" | "webp_anim"
                    )
                    || format
                        .tags
                        .as_ref()
                        .and_then(|tags| tags.major_brand.as_deref())
                        .is_some_and(|brand| {
                            matches!(
                                brand.trim(),
                                "avif" | "avis" | "heic" | "heix" | "mif1" | "msf1"
                            )
                        })
            });
            if image && !audio {
                InputKind::Image
            } else {
                InputKind::Video { audio }
            }
        } else if audio {
            InputKind::Audio
        } else {
            InputKind::Unknown
        }
    }
    fn duration(&self) -> f64 {
        self.format
            .as_ref()
            .and_then(|format| format.duration.as_deref())
            .and_then(|duration| duration.parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(0.0)
    }

    fn is_animated_image(&self) -> bool {
        self.format.as_ref().is_some_and(|format| {
            matches!(
                format.format_name.as_deref(),
                Some("gif" | "apng" | "webp_anim")
            )
        })
    }

    fn first(&self, kind: &str) -> Option<&Stream> {
        self.streams
            .iter()
            .find(|stream| stream.readable() && stream.codec_type.as_deref() == Some(kind))
    }

    fn visual(&self, allow_cover: bool) -> Option<&Stream> {
        self.streams
            .iter()
            .find(|stream| {
                stream.readable()
                    && stream.codec_type.as_deref() == Some("video")
                    && stream
                        .disposition
                        .as_ref()
                        .is_none_or(|disposition| disposition.attached_pic == 0)
            })
            .or_else(|| {
                if allow_cover {
                    self.first("video")
                } else {
                    None
                }
            })
    }
}

impl Stream {
    fn readable(&self) -> bool {
        self.codec_name
            .as_deref()
            .is_some_and(|codec| codec != "unknown")
            && match self.codec_type.as_deref() {
                Some("video") => self.width.unwrap_or(0) > 0 && self.height.unwrap_or(0) > 0,
                Some("audio") => {
                    self.channels.unwrap_or(0) > 0
                        && self
                            .sample_rate
                            .as_deref()
                            .and_then(|rate| rate.parse::<u32>().ok())
                            .is_some_and(|rate| rate > 0)
                }
                _ => false,
            }
    }
}

impl Engine {
    fn in_directory(directory: &Path) -> Option<Self> {
        let engine = Self {
            ffmpeg: directory.join("ffmpeg.exe"),
            ffprobe: directory.join("ffprobe.exe"),
        };
        (engine.ffmpeg.is_file() && engine.ffprobe.is_file()).then_some(engine)
    }

    pub fn locate() -> Result<Self, String> {
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let directory = executable.parent().ok_or("App directory not found")?;
        Self::in_directory(&directory.join("tools/ffmpeg"))
            .or_else(|| Self::in_directory(directory))
            .ok_or_else(|| {
                "FFmpeg is missing. Keep the tools/ffmpeg folder next to FilEx.exe.".into()
            })
    }

    fn probe(&self, input: &Path) -> Result<MediaInfo, ConversionError> {
        if has_webp_animation_header(input) {
            return self.probe_with_demuxer(input, Some("webp_anim"));
        }
        let info = self.probe_with_demuxer(input, None)?;
        if info.visual(false).is_none()
            && info
                .format
                .as_ref()
                .and_then(|format| format.format_name.as_deref())
                == Some("image2")
        {
            // image2 can select a decoder by extension, especially for extended Windows paths.
            // image2pipe can identify a single image by its contents without changing its path.
            return self.probe_with_demuxer(input, Some("image2pipe"));
        }
        Ok(info)
    }

    fn probe_with_demuxer(
        &self,
        input: &Path,
        demuxer: Option<&'static str>,
    ) -> Result<MediaInfo, ConversionError> {
        let mut probe = command(&self.ffprobe);
        probe.args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-show_entries",
            "stream=index,codec_name,codec_type,width,height,sample_rate,channels:stream_disposition=attached_pic:format=duration,format_name:format_tags=major_brand",
            "-of",
            "json",
        ]);
        media_input(&mut probe, input, demuxer);
        let output = probe.output()?;
        if !output.status.success() {
            return Err(ConversionError::Failed(format!(
                "Cannot read this media file. {}",
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .take(700)
                    .collect::<String>()
            )));
        }
        let mut info: MediaInfo = serde_json::from_slice(&output.stdout).map_err(|error| {
            ConversionError::Failed(format!("Could not read the media tracks: {error}"))
        })?;
        info.input_demuxer = demuxer;
        Ok(info)
    }

    pub fn detect(engine: Option<&Self>, path: &Path) -> InputKind {
        if formats::is_txt(path) {
            return InputKind::Unknown;
        }
        if is_svg(path) {
            return if load_svg(path).is_ok() {
                InputKind::Image
            } else {
                InputKind::Unknown
            };
        }
        engine
            .and_then(|engine| engine.probe(path).ok())
            .map_or(InputKind::Unknown, |info| info.kind())
    }

    /// Encode to a private temporary file, then publish without replacing any existing path.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn convert(
        &self,
        input: &Path,
        destination: Option<&Path>,
        format: &Format,
        collision: CollisionPolicy,
        cancel: &AtomicBool,
        progress: impl FnMut(f32),
    ) -> Result<PathBuf, ConversionError> {
        self.convert_with(input, destination, format, collision, false, cancel, progress)
    }

    /// Like `convert`; with `watermark`, the output name gets "-FilEx" appended.
    #[allow(clippy::too_many_arguments)]
    pub fn convert_with(
        &self,
        input: &Path,
        destination: Option<&Path>,
        format: &Format,
        collision: CollisionPolicy,
        watermark: bool,
        cancel: &AtomicBool,
        mut progress: impl FnMut(f32),
    ) -> Result<PathBuf, ConversionError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(ConversionError::Cancelled);
        }
        if formats::is_txt(input) {
            return Err(ConversionError::Failed(formats::TXT_UNSUPPORTED.into()));
        }
        let input = input.canonicalize()?;
        if formats::is_txt(&input) {
            return Err(ConversionError::Failed(formats::TXT_UNSUPPORTED.into()));
        }
        let directory = destination
            .map(Path::to_owned)
            .unwrap_or_else(|| input.parent().unwrap().join("Converted"));
        std::fs::create_dir_all(&directory)?;
        let mut stem = input.file_stem().unwrap_or_default().to_os_string();
        if watermark {
            stem.push("-FilEx");
        }
        if collision == CollisionPolicy::Skip {
            let path = output_path(&directory, &stem, format.extension, 0);
            match path.symlink_metadata() {
                Ok(_) => return Err(ConversionError::Skipped),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let temporary = tempfile::Builder::new()
            .prefix(".filex-")
            .suffix(".part")
            .tempfile_in(&directory)?;
        let raster = if is_svg(&input) {
            if !format.supports(InputKind::Image) {
                return Err(ConversionError::Failed(
                    "Choose an image format for this SVG.".into(),
                ));
            }
            Some(rasterize_svg(&input)?)
        } else {
            None
        };
        let source = raster.as_ref().map_or(input.as_path(), |png| png.path());
        self.encode_media(source, temporary.path(), format, cancel, &mut progress)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(ConversionError::Cancelled);
        }
        if temporary.as_file().metadata()?.len() == 0 {
            return Err(ConversionError::Failed(
                "FFmpeg produced an empty file.".into(),
            ));
        }
        let path = publish(
            temporary,
            &directory,
            &stem,
            format.extension,
            collision,
        )?;
        progress(1.0);
        Ok(path)
    }

    fn encode_media(
        &self,
        input: &Path,
        output: &Path,
        format: &Format,
        cancel: &AtomicBool,
        mut progress: impl FnMut(f32),
    ) -> Result<(), ConversionError> {
        let info = self.probe(input)?;
        let duration = info.duration();
        if cancel.load(Ordering::Relaxed) {
            return Err(ConversionError::Cancelled);
        }
        let mut process = command(&self.ffmpeg);
        process.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-protocol_whitelist",
            "file,pipe",
        ]);
        media_input(&mut process, input, info.input_demuxer);
        configure_output(&mut process, format, &info)?;
        process
            .args([
                "-progress",
                "pipe:1",
                "-stats_period",
                "0.1",
                "-nostats",
                "-f",
                format.muxer,
            ])
            .arg(output)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = process.spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (sender, receiver) = mpsc::sync_channel(16);
        let progress_reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(time) = line
                    .strip_prefix("out_time_us=")
                    .and_then(|v| v.parse::<f64>().ok())
                {
                    let _ = sender.try_send(time / 1_000_000.0);
                }
            }
        });
        let error_reader = thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut tail = VecDeque::new();
            let mut buffer = [0; 4096];
            while let Ok(count) = reader.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                tail.extend(&buffer[..count]);
                while tail.len() > 8192 {
                    tail.pop_front();
                }
            }
            String::from_utf8_lossy(&tail.into_iter().collect::<Vec<_>>()).into_owned()
        });
        let result = loop {
            for seconds in receiver.try_iter() {
                if duration > 0.0 {
                    progress((seconds / duration).clamp(0.0, 0.99) as f32);
                }
            }
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                break Err(ConversionError::Cancelled);
            }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(ConversionError::from(error));
                }
            }
        };
        let _ = progress_reader.join();
        let error_text = error_reader
            .join()
            .unwrap_or_else(|_| "FFmpeg stopped unexpectedly.".into());
        let status = result?;
        if !status.success() {
            return Err(ConversionError::Failed(error_text));
        }
        Ok(())
    }
}

fn is_svg(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

fn has_webp_animation_header(path: &Path) -> bool {
    let mut header = [0; 21];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && &header[..4] == b"RIFF"
        && &header[8..16] == b"WEBPVP8X"
        && header[20] & 0x02 != 0
}

pub(crate) fn system_fonts() -> std::sync::Arc<usvg::fontdb::Database> {
    static FONTS: std::sync::OnceLock<std::sync::Arc<usvg::fontdb::Database>> =
        std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut fonts = usvg::fontdb::Database::new();
            fonts.load_system_fonts();
            std::sync::Arc::new(fonts)
        })
        .clone()
}

fn load_svg(path: &Path) -> Result<usvg::Tree, ConversionError> {
    const MAX_SVG_BYTES: u64 = 16 * 1024 * 1024;
    let mut source = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_SVG_BYTES + 1)
        .read_to_end(&mut source)?;
    if source.len() as u64 > MAX_SVG_BYTES || source.starts_with(&[0x1f, 0x8b]) {
        return Err(ConversionError::Failed(
            "Use an uncompressed SVG file under 16 MiB.".into(),
        ));
    }
    let options = usvg::Options {
        fontdb: system_fonts(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _| None),
            ..Default::default()
        },
        ..Default::default()
    };
    usvg::Tree::from_data(&source, &options)
        .map_err(|error| ConversionError::Failed(format!("Cannot read this SVG. {error}")))
}

fn rasterize_svg(path: &Path) -> Result<tempfile::NamedTempFile, ConversionError> {
    let tree = load_svg(path)?;
    let size = tree.size();
    let scale = (8192.0 / size.width().max(size.height())).min(1.0);
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;
    let mut raster = tiny_skia::Pixmap::new(width, height).ok_or_else(|| {
        ConversionError::Failed("Could not allocate an image for this SVG.".into())
    })?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut raster.as_mut(),
    );
    let bytes = raster
        .encode_png()
        .map_err(|error| ConversionError::Failed(format!("Could not render the SVG: {error}")))?;
    let mut png = tempfile::Builder::new()
        .prefix("filex-svg-")
        .suffix(".png")
        .tempfile()?;
    png.write_all(&bytes)?;
    Ok(png)
}

fn configure_output(
    process: &mut Command,
    format: &Format,
    info: &MediaInfo,
) -> Result<(), ConversionError> {
    let stream = match format.media {
        Media::Audio => info
            .first("audio")
            .ok_or("This file has no audio track to convert."),
        Media::Video => info
            .visual(false)
            .ok_or("This file has no video track to convert."),
        Media::Still | Media::Animation => info
            .visual(true)
            .ok_or("This file has no image or video frames."),
    }
    .map_err(|message| ConversionError::Failed(message.into()))?;
    process.args(["-map", &format!("0:{}", stream.index)]);
    let animated_webp = format.id == "webp" && info.is_animated_image();
    match format.media {
        Media::Video => {
            process.args(["-map", "0:a:0?"]);
            process.args([
                "-vf",
                "pad=ceil(iw/2)*2:ceil(ih/2)*2",
                "-pix_fmt",
                "yuv420p",
            ]);
        }
        Media::Still if !animated_webp => {
            process.args(["-frames:v", "1"]);
            if format.muxer == "image2" {
                process.args(["-update", "1"]);
            }
        }
        Media::Audio if format.id == "mp3" => {
            if stream.channels.unwrap_or(0) > 2 {
                process.args(["-ac", "2"]);
            }
            let rate = stream
                .sample_rate
                .as_deref()
                .and_then(|rate| rate.parse::<u32>().ok())
                .unwrap_or(0);
            let supported = match rate {
                32000 | 44100 | 48000 => rate,
                0..=44100 => 44100,
                _ => 48000,
            };
            process.args(["-ar", &supported.to_string()]);
        }
        _ => {}
    }
    if format.id == "gif" {
        // The encoder's built-in palette distorts colours and dithers noisily.
        // Small animations share one palette built from all frames; larger or
        // video inputs use one palette per frame so no frames are buffered.
        let pixels = u64::from(stream.width.unwrap_or(0)) * u64::from(stream.height.unwrap_or(0));
        let shared = pixels <= 1_000_000 && (info.is_animated_image() || info.kind() == InputKind::Image);
        process.args([
            "-vf",
            if shared {
                "split[a][b];[a]palettegen=reserve_transparent=1:stats_mode=full[p];[b][p]paletteuse=dither=sierra2_4a:alpha_threshold=128:diff_mode=rectangle"
            } else {
                "split[a][b];[a]palettegen=reserve_transparent=1:stats_mode=single[p];[b][p]paletteuse=new=1:dither=sierra2_4a:alpha_threshold=128"
            },
        ]);
    }
    if animated_webp {
        process.args(["-c:v", "libwebp_anim", "-quality", "90", "-loop", "0"]);
    } else {
        process.args(format.arguments);
    }
    if info.is_animated_image() && (animated_webp || format.media == Media::Animation) {
        process.args(["-fps_mode", "passthrough", "-enc_time_base", "demux"]);
    }
    Ok(())
}

fn output_path(directory: &Path, stem: &std::ffi::OsStr, extension: &str, suffix: u32) -> PathBuf {
    let mut name = stem.to_os_string();
    if suffix > 0 {
        name.push(format!(" ({suffix})"));
    }
    name.push(format!(".{extension}"));
    directory.join(name)
}

pub(crate) fn publish(
    mut temporary: tempfile::NamedTempFile,
    directory: &Path,
    stem: &std::ffi::OsStr,
    extension: &str,
    collision: CollisionPolicy,
) -> Result<PathBuf, ConversionError> {
    for suffix in 0..100_000 {
        let path = output_path(directory, stem, extension, suffix);
        match temporary.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                if collision == CollisionPolicy::Skip {
                    return Err(ConversionError::Skipped);
                }
                temporary = error.file
            }
            Err(error) => return Err(ConversionError::from(error.error)),
        }
    }
    Err(ConversionError::Failed(
        "Too many files with the same name in the output folder.".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn svg_detection_and_rasterization_preserve_size_and_transparency() {
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().join("sample.SVG");
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24">
            <rect x="4" y="4" width="16" height="12" fill="red"/>
        </svg>"#;
        std::fs::write(&input, svg).unwrap();
        assert_eq!(Engine::detect(None, &input), InputKind::Image);
        let png = rasterize_svg(&input).unwrap();
        let image = tiny_skia::Pixmap::decode_png(&std::fs::read(png.path()).unwrap()).unwrap();
        assert_eq!((image.width(), image.height()), (32, 24));
        assert_eq!(image.pixel(0, 0).unwrap().alpha(), 0);
        assert_eq!(image.pixel(5, 5).unwrap().red(), 255);
        assert_eq!(std::fs::read(&input).unwrap(), svg);
        std::fs::write(&input, b"not an SVG").unwrap();
        assert_eq!(Engine::detect(None, &input), InputKind::Unknown);
    }

    #[test]
    #[ignore = "exercises every output recipe with the bundled FFmpeg"]
    fn bundled_ffmpeg_can_write_each_format() {
        let engine =
            Engine::in_directory(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/ffmpeg"))
                .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let video = directory.path().join("sample.mkv");
        let text = directory.path().join("sample.txt");
        let fixtures = command(&engine.ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=128x96:rate=25",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "1",
                "-c:v",
                "mpeg4",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&video)
            .output()
            .unwrap();
        assert!(
            fixtures.status.success(),
            "{}",
            String::from_utf8_lossy(&fixtures.stderr)
        );
        std::fs::write(&text, "FilEx supports media files.").unwrap();
        assert_eq!(Engine::detect(Some(&engine), &text), InputKind::Unknown);
        let invalid_png = directory.path().join("invalid.png");
        std::fs::copy(&text, &invalid_png).unwrap();
        assert_eq!(
            Engine::detect(Some(&engine), &invalid_png.canonicalize().unwrap()),
            InputKind::Unknown
        );
        assert!(crate::formats::find(std::ffi::OsStr::new("txt")).is_none());
        assert!(crate::formats::find(std::ffi::OsStr::new("html")).is_none());
        assert_eq!(
            Engine::detect(Some(&engine), &video),
            InputKind::Video { audio: true }
        );

        let image = engine
            .convert(
                &video,
                Some(directory.path()),
                profile("png"),
                CollisionPolicy::AddNumber,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        let renamed = directory.path().join("photo-with-wrong-extension.mp4");
        std::fs::copy(&image, &renamed).unwrap();
        assert_eq!(Engine::detect(Some(&engine), &renamed), InputKind::Image);
        let webp = engine
            .convert(
                &image,
                Some(directory.path()),
                profile("webp"),
                CollisionPolicy::AddNumber,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        let disguised = directory.path().join("WebP with PNG extension.png");
        std::fs::copy(webp, &disguised).unwrap();
        let disguised = disguised.canonicalize().unwrap();
        assert_eq!(Engine::detect(Some(&engine), &disguised), InputKind::Image);
        let jpeg = engine
            .convert(
                &disguised,
                Some(directory.path()),
                profile("jpg"),
                CollisionPolicy::AddNumber,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert!(engine.probe(&jpeg).unwrap().visual(false).is_some());
        let txt = directory.path().join("image.TXT");
        std::fs::copy(&image, &txt).unwrap();
        let batch = crate::file_selection::inspect_paths(vec![image.clone(), txt.clone()]);
        assert_eq!(batch.files.len(), 1);
        assert_eq!(
            batch.files[0].name,
            image.file_name().unwrap().to_string_lossy()
        );
        assert_eq!(batch.rejected, ["image.TXT: TXT files are not supported."]);
        assert_eq!(Engine::detect(Some(&engine), &txt), InputKind::Unknown);
        let rejected_output = directory.path().join("rejected-output");
        let error = engine.convert(
            &txt,
            Some(&rejected_output),
            profile("png"),
            CollisionPolicy::AddNumber,
            &AtomicBool::new(false),
            |_| {},
        );
        assert!(
            matches!(error, Err(ConversionError::Failed(message)) if message == formats::TXT_UNSUPPORTED)
        );
        assert!(!rejected_output.exists());
        let gif_id =
            crate::formats::for_selection(&[InputKind::Image, InputKind::Video { audio: false }])
                .iter()
                .map(|format| format.id)
                .collect::<Vec<_>>();
        assert_eq!(gif_id, ["gif"]);

        let mut failures = Vec::new();
        let cancel = AtomicBool::new(false);
        for format in crate::formats::all() {
            let source = match format.media {
                Media::Still => &image,
                _ => &video,
            };
            let target = directory.path().join(format.id);
            match engine.convert(
                source,
                Some(&target),
                format,
                CollisionPolicy::AddNumber,
                &cancel,
                |_| {},
            ) {
                Ok(path) => {
                    assert_eq!(path.extension().unwrap(), format.extension);
                    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
                    match engine.probe(&path) {
                        Ok(info) if !info.streams.is_empty() => {}
                        result => failures.push(format!(
                            "{}: could not read produced file ({:?})",
                            format.id,
                            result.err()
                        )),
                    }
                }
                Err(error) => failures.push(format!("{}: {error:?}", format.id)),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    #[ignore = "uses the bundled FFmpeg to verify animated WebP input and output"]
    fn animated_webp_converts_as_an_image_and_keeps_frames_in_animated_outputs() {
        use image::AnimationDecoder;

        let engine =
            Engine::in_directory(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/ffmpeg"))
                .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let gif = directory.path().join("colors.gif");
        {
            let mut encoder = gif::Encoder::new(
                std::fs::File::create(&gif).unwrap(),
                24,
                16,
                &[255, 0, 0, 0, 255, 0, 0, 0, 255],
            )
            .unwrap();
            for (color, delay) in [5, 15, 25].into_iter().enumerate() {
                let mut frame =
                    gif::Frame::from_indexed_pixels(24, 16, vec![color as u8; 384], None);
                frame.delay = delay;
                frame.dispose = gif::DisposalMethod::Keep;
                encoder.write_frame(&frame).unwrap();
            }
        }
        let cancel = AtomicBool::new(false);
        let convert = |source: &Path, id| {
            engine
                .convert(
                    source,
                    Some(directory.path()),
                    profile(id),
                    CollisionPolicy::AddNumber,
                    &cancel,
                    |_| {},
                )
                .unwrap()
        };
        let webp = convert(&gif, "webp");
        let assert_webp_frames = |path| {
            let decoder = image::codecs::webp::WebPDecoder::new(BufReader::new(
                std::fs::File::open(path).unwrap(),
            ))
            .unwrap();
            assert!(decoder.has_animation());
            let frames = decoder.into_frames().collect_frames().unwrap();
            assert_eq!(frames.len(), 3);
            assert_eq!(frames[0].delay().numer_denom_ms(), (50, 1));
            assert_eq!(frames[1].delay().numer_denom_ms(), (150, 1));
        };
        assert_webp_frames(&webp);
        assert_eq!(Engine::detect(Some(&engine), &webp), InputKind::Image);
        assert_webp_frames(&convert(&webp, "webp"));
        let animated_gif = convert(&webp, "gif");
        assert_eq!(
            crate::compression::decode_gif(&animated_gif)
                .unwrap()
                .into_frames()
                .collect_frames()
                .unwrap()
                .len(),
            3
        );
        let png = convert(&webp, "png");
        assert_eq!(image::open(png).unwrap().to_rgba8().dimensions(), (24, 16));
    }

    #[test]
    fn publishing_preserves_existing_files_and_handles_unicode_names() {
        let directory = tempfile::tempdir().unwrap();
        let existing = directory.path().join("Grüße 日本語.mp3");
        std::fs::write(&existing, b"original").unwrap();
        let mut temporary = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        temporary.write_all(b"converted").unwrap();
        let output = publish(
            temporary,
            directory.path(),
            std::ffi::OsStr::new("Grüße 日本語"),
            "mp3",
            CollisionPolicy::AddNumber,
        )
        .unwrap();
        assert_eq!(output.file_name().unwrap(), "Grüße 日本語 (1).mp3");
        assert_eq!(std::fs::read(existing).unwrap(), b"original");
        assert_eq!(std::fs::read(output).unwrap(), b"converted");
    }

    fn profile(id: &str) -> &'static Format {
        crate::formats::find(id.as_ref()).unwrap()
    }

    #[test]
    fn skip_handles_a_collision_at_publication_without_replacing_or_leaving_temporary_files() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("same.mp3");
        std::fs::write(&target, b"existing").unwrap();
        let mut temporary = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        temporary.write_all(b"new output").unwrap();
        assert!(matches!(
            publish(
                temporary,
                directory.path(),
                std::ffi::OsStr::new("same"),
                "mp3",
                CollisionPolicy::Skip
            ),
            Err(ConversionError::Skipped)
        ));
        assert_eq!(std::fs::read(&target).unwrap(), b"existing");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    #[ignore = "requires bundled FFmpeg; set FILEX_TEST_INPUT and FILEX_TEST_OUTPUT for the real-media test"]
    fn real_media_conversion_and_failure_cleanup() {
        let engine =
            Engine::in_directory(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/ffmpeg"))
                .expect("bundled FFmpeg");
        let input = PathBuf::from(std::env::var_os("FILEX_TEST_INPUT").expect("FILEX_TEST_INPUT"));
        let destination =
            PathBuf::from(std::env::var_os("FILEX_TEST_OUTPUT").expect("FILEX_TEST_OUTPUT"));
        let original = std::fs::read(&input).unwrap();
        let cancel = AtomicBool::new(false);
        let output = engine
            .convert(
                &input,
                Some(&destination),
                profile("mp3"),
                CollisionPolicy::AddNumber,
                &cancel,
                |_| {},
            )
            .unwrap();
        assert_eq!(std::fs::read(&input).unwrap(), original);
        assert!(engine.probe(&output).unwrap().duration() > 0.0);
        let decoded = command(&engine.ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(&output)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        assert!(decoded.status.success());
        println!("Verified MP3: {}", output.display());
        let scratch = tempfile::tempdir().unwrap();
        let settings = crate::settings::Settings {
            destination: crate::settings::Destination::Custom(scratch.path().to_owned()),
            batch_folders: true,
            collision: CollisionPolicy::Skip,
            ..crate::settings::Settings::default()
        };
        let mut directories = crate::settings::OutputDirectories::new(settings.clone());
        let batch = directories.for_input(&input).unwrap();
        let converted = engine
            .convert(
                &input,
                Some(&batch),
                profile("mp3"),
                settings.collision,
                &cancel,
                |_| {},
            )
            .unwrap();
        let completed = std::fs::read(&converted).unwrap();
        assert!(matches!(
            engine.convert(
                &input,
                Some(&batch),
                profile("mp3"),
                settings.collision,
                &cancel,
                |_| {}
            ),
            Err(ConversionError::Skipped)
        ));
        assert_eq!(std::fs::read(&converted).unwrap(), completed);
        assert_eq!(std::fs::read_dir(&batch).unwrap().count(), 1);
        assert_ne!(
            crate::settings::OutputDirectories::new(settings)
                .for_input(&input)
                .unwrap(),
            batch
        );
        assert_eq!(std::fs::read(&input).unwrap(), original);
        for format in [profile("wav"), profile("alac")] {
            let path = engine
                .convert(
                    &input,
                    Some(scratch.path()),
                    format,
                    CollisionPolicy::AddNumber,
                    &cancel,
                    |_| {},
                )
                .unwrap();
            assert!(engine.probe(&path).unwrap().duration() > 0.0);
        }
        let broken = scratch.path().join("broken.mp4");
        std::fs::write(&broken, b"not media").unwrap();
        let before = std::fs::read_dir(scratch.path()).unwrap().count();
        assert!(
            engine
                .convert(
                    &broken,
                    Some(scratch.path()),
                    profile("mp3"),
                    CollisionPolicy::AddNumber,
                    &cancel,
                    |_| {}
                )
                .is_err()
        );
        assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), before);
        let silent = scratch.path().join("silent.png");
        let generated = command(&engine.ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=16x16",
                "-frames:v",
                "1",
            ])
            .arg(&silent)
            .output()
            .unwrap();
        assert!(generated.status.success());
        let jpeg = engine
            .convert(
                &silent,
                Some(scratch.path()),
                profile("jpg"),
                CollisionPolicy::AddNumber,
                &cancel,
                |_| {},
            )
            .unwrap();
        assert_eq!(jpeg.extension().unwrap(), "jpg");
        assert!(engine.probe(&jpeg).unwrap().visual(false).is_some());
        assert!(
            matches!(engine.convert(&silent, Some(scratch.path()), profile("mp3"), CollisionPolicy::AddNumber, &cancel, |_| {}), Err(ConversionError::Failed(message)) if message.contains("no audio track"))
        );
        let long_audio = scratch.path().join("long.wav");
        let generated = command(&engine.ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=120",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&long_audio)
            .output()
            .unwrap();
        assert!(generated.status.success());
        let before_cancel = std::fs::read_dir(scratch.path()).unwrap().count();
        let cancelled = engine.convert(
            &long_audio,
            Some(scratch.path()),
            profile("mp3"),
            CollisionPolicy::AddNumber,
            &cancel,
            |fraction| {
                if fraction > 0.0 && fraction < 1.0 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        );
        assert!(matches!(cancelled, Err(ConversionError::Cancelled)));
        assert_eq!(
            std::fs::read_dir(scratch.path()).unwrap().count(),
            before_cancel
        );
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            engine.convert(
                &input,
                Some(scratch.path()),
                profile("mp3"),
                CollisionPolicy::AddNumber,
                &cancel,
                |_| {}
            ),
            Err(ConversionError::Cancelled)
        ));
    }
}
