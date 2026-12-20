use crate::FormatOption;
use serde::{Deserialize, Serialize};
use slint::{ModelRc, VecModel};
use std::ffi::OsStr;
use std::path::Path;

pub const TXT_UNSUPPORTED: &str = "TXT files are not supported.";

pub fn is_txt(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Audio,
    Video,
    Still,
    Animation,
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum InputKind {
    Audio,
    Video {
        audio: bool,
    },
    Image,
    #[default]
    Unknown,
}

impl InputKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Audio => "Audio",
            Self::Video { .. } => "Video",
            Self::Image => "Image",
            Self::Unknown => "Unsupported type",
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Image,
    Video,
    Audio,
}

impl Group {
    pub const ALL: [Self; 3] = [Self::Image, Self::Video, Self::Audio];

    pub fn from_input(kind: InputKind) -> Option<Self> {
        match kind {
            InputKind::Image => Some(Self::Image),
            InputKind::Video { .. } => Some(Self::Video),
            InputKind::Audio => Some(Self::Audio),
            InputKind::Unknown => None,
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(index: i32) -> Option<Self> {
        Self::ALL.get(usize::try_from(index).ok()?).copied()
    }

    pub fn default_options(self) -> impl Iterator<Item = &'static Format> {
        let sample = match self {
            Self::Image => InputKind::Image,
            Self::Video => InputKind::Video { audio: true },
            Self::Audio => InputKind::Audio,
        };
        all().filter(move |format| format.supports(sample))
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "Images",
            Self::Video => "Videos",
            Self::Audio => "Audio",
        }
    }

    pub fn preferred_output(self) -> &'static str {
        match self {
            Self::Audio => "mp3",
            Self::Video => "mp4",
            Self::Image => "jpg",
        }
    }
}

#[derive(Debug)]
pub struct Format {
    pub id: &'static str,
    pub label: &'static str,
    pub extension: &'static str,
    pub muxer: &'static str,
    pub media: Media,
    pub arguments: &'static [&'static str],
}

impl Format {
    pub fn ui_option(&self) -> FormatOption {
        let (name, codec) = self.label.split_once(" · ").unwrap_or((self.label, ""));
        FormatOption {
            id: self.id.into(),
            label: self.label.into(),
            name: name.into(),
            codec: codec.into(),
        }
    }

    pub fn supports(&self, input: InputKind) -> bool {
        match self.media {
            Media::Audio => matches!(input, InputKind::Audio | InputKind::Video { audio: true }),
            Media::Video => matches!(input, InputKind::Video { .. }),
            Media::Still => input == InputKind::Image,
            Media::Animation => matches!(input, InputKind::Image | InputKind::Video { .. }),
        }
    }
}

// Each recipe writes one self-contained local file. Containers with several
// possible codecs have separate labels and stable IDs (e.g. H.264 and HEVC).
macro_rules! recipe {
    ($id:literal, $label:literal, $ext:literal, $muxer:literal, $media:ident; $($arg:literal),+ $(,)?) => {
        Format { id: $id, label: $label, extension: $ext, muxer: $muxer,
            media: Media::$media, arguments: &[$($arg),+] }
    };
}

const AUDIO: &[Format] = &[
    recipe!("mp3", "MP3", "mp3", "mp3", Audio; "-c:a", "libmp3lame", "-b:a", "320k", "-compression_level", "0"),
    recipe!("wav", "WAV", "wav", "wav", Audio; "-c:a", "pcm_f32le"),
    recipe!("m4a", "M4A · AAC", "m4a", "ipod", Audio; "-c:a", "aac", "-b:a", "256k"),
    recipe!("alac", "M4A · ALAC", "m4a", "ipod", Audio; "-c:a", "alac"),
];

const VIDEO: &[Format] = &[
    recipe!("mp4", "MP4 · H.264", "mp4", "mp4", Video; "-c:v", "libx264", "-crf", "19", "-preset", "medium", "-movflags", "+faststart", "-c:a", "aac", "-b:a", "192k"),
    recipe!("hevc", "MP4 · HEVC", "mp4", "mp4", Video; "-c:v", "libx265", "-crf", "22", "-preset", "medium", "-tag:v", "hvc1", "-movflags", "+faststart", "-c:a", "aac", "-b:a", "192k"),
    recipe!("av1", "MP4 · AV1", "mp4", "mp4", Video; "-c:v", "libaom-av1", "-crf", "27", "-b:v", "0", "-cpu-used", "6", "-movflags", "+faststart", "-c:a", "aac", "-b:a", "192k"),
    recipe!("mkv", "MKV · H.264", "mkv", "matroska", Video; "-c:v", "libx264", "-crf", "19", "-c:a", "aac", "-b:a", "192k"),
    recipe!("mov", "MOV · H.264", "mov", "mov", Video; "-c:v", "libx264", "-crf", "19", "-movflags", "+faststart", "-c:a", "aac", "-b:a", "192k"),
];

const IMAGES: &[Format] = &[
    recipe!("png", "PNG", "png", "image2", Still; "-c:v", "png"),
    recipe!("jpg", "JPG", "jpg", "image2", Still; "-c:v", "mjpeg", "-q:v", "2"),
    recipe!("webp", "WebP", "webp", "webp", Still; "-c:v", "libwebp", "-quality", "90"),
    recipe!("avif", "AVIF", "avif", "avif", Still; "-c:v", "libaom-av1", "-still-picture", "1", "-crf", "20", "-b:v", "0", "-cpu-used", "6", "-pix_fmt", "yuv444p"),
    recipe!("bmp", "BMP", "bmp", "image2", Still; "-c:v", "bmp"),
    recipe!("tiff", "TIFF", "tiff", "image2", Still; "-c:v", "tiff", "-compression_algo", "deflate"),
    recipe!("gif", "GIF", "gif", "gif", Animation; "-c:v", "gif", "-loop", "0"),
    recipe!("ico", "ICO", "ico", "ico", Still; "-c:v", "png", "-vf", "scale=256:256:force_original_aspect_ratio=decrease", "-pix_fmt", "rgba"),
];

pub fn all() -> impl Iterator<Item = &'static Format> {
    [VIDEO, AUDIO, IMAGES].into_iter().flatten()
}

pub fn find(id: &OsStr) -> Option<&'static Format> {
    all().find(|format| id == format.id)
}

/// Extensions that name the same format, so a file is never offered a conversion to itself.
pub fn canonical_extension(extension: &str) -> String {
    let lower = extension.trim_start_matches('.').to_ascii_lowercase();
    match lower.as_str() {
        "jpeg" | "jfif" => "jpg".into(),
        "tif" => "tiff".into(),
        "wave" => "wav".into(),
        _ => lower,
    }
}

/// True when the format writes files with this extension.
pub fn same_extension(format: &Format, extension: &str) -> bool {
    canonical_extension(extension) == canonical_extension(format.extension)
}

/// True when a file already has the format's extension, e.g. photo.png and PNG.
pub fn is_own_format(format: &Format, path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| same_extension(format, extension))
}

pub fn for_selection(kinds: &[InputKind]) -> Vec<&'static Format> {
    all()
        .filter(|format| !kinds.is_empty() && kinds.iter().all(|&kind| format.supports(kind)))
        .collect()
}

pub fn ui_options(formats: &[&Format]) -> ModelRc<FormatOption> {
    ModelRc::new(VecModel::from(
        formats
            .iter()
            .map(|format| format.ui_option())
            .collect::<Vec<_>>(),
    ))
}

// The Explorer uses extensions (fast Shell properties), then the conversion
// process checks the actual file. Include older readable sources even though
// the output list only offers current formats.
pub const EXPLORER_INPUTS: &[(InputKind, &[&str])] = &[
    (
        InputKind::Image,
        &[
            "svg", "png", "jpg", "jpeg", "jfif", "webp", "avif", "bmp", "dib", "tif", "tiff",
            "gif", "apng", "ico", "heic", "heif", "jxl", "jp2", "tga", "qoi", "exr", "ppm", "pgm",
            "pam",
        ],
    ),
    (
        InputKind::Video { audio: true },
        &[
            "mp4", "m4v", "mkv", "webm", "mov", "avi", "mpg", "mpeg", "ts", "m2ts", "mts", "wmv",
            "flv", "3gp", "3g2", "ogv", "vob", "asf", "nut", "mxf",
        ],
    ),
    (
        InputKind::Audio,
        &[
            "mp3", "wav", "wave", "flac", "m4a", "aac", "alac", "opus", "ogg", "oga", "aif",
            "aiff", "caf", "au", "wma", "mp2", "ac3", "eac3", "wv", "tta", "mka", "amr", "spx",
            "aifc", "ape",
        ],
    ),
];
