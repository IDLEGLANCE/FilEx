use crate::conversion::{ConversionError, publish};
use crate::image_tools::Edits;
use crate::settings::{OutputDirectories, Settings};
use crate::webp_animation;
use image::codecs::{gif::GifDecoder, jpeg::JpegEncoder, png, webp};
use image::imageops::{FilterType, resize};
use image::metadata::LoopCount;
use image::{
    AnimationDecoder, ColorType, DynamicImage, Frame, Frames, ImageDecoder, ImageEncoder,
    ImageFormat, ImageReader, Limits, RgbaImage,
};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tempfile::NamedTempFile;

pub(crate) type Pixels = SharedPixelBuffer<Rgba8Pixel>;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const PREVIEW_SIZE: u32 = 1600;
pub(crate) const INPUT_EXTENSIONS: &[&str] = &["jpg", "jpeg", "jfif", "png", "webp", "gif"];

pub(crate) struct Source {
    local_path: Option<PathBuf>,
    pub name: std::ffi::OsString,
    pub bytes: u64,
    pub original: Pixels,
    media: Media,
}

enum Media {
    Still {
        image: DynamicImage,
        format: ImageFormat,
        profile: Option<Vec<u8>>,
    },
    Animation(NamedTempFile, AnimationFormat),
}

#[derive(Clone, Copy)]
enum AnimationFormat {
    Gif,
    WebP,
}

impl AnimationFormat {
    fn frames(self, path: &Path) -> Result<Frames<'static>> {
        Ok(match self {
            Self::Gif => decode_gif(path)?.into_frames(),
            Self::WebP => decode_webp(path)?.into_frames(),
        })
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Gif => "gif",
            Self::WebP => "webp",
        }
    }
}

pub(crate) struct Preview {
    pub bytes: u64,
    pub quality: u8,
    pub edits: Edits,
    pub image: Pixels,
    pub file: NamedTempFile,
    extension: &'static str,
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(192 * 1024 * 1024);
    limits
}

pub(crate) fn decode_gif(path: &Path) -> Result<GifDecoder<BufReader<File>>> {
    let mut decoder = GifDecoder::new(BufReader::new(File::open(path)?))?;
    decoder.set_limits(limits())?;
    Ok(decoder)
}

fn decode_webp(path: &Path) -> Result<webp::WebPDecoder<BufReader<File>>> {
    let decoder = webp::WebPDecoder::new(BufReader::new(File::open(path)?))?;
    if decoder.has_animation() {
        let (width, height) = decoder.dimensions();
        limits().reserve_buffer(width, height, ColorType::Rgba8)?;
    }
    Ok(decoder)
}

pub(crate) fn frame_duration(frame: &Frame) -> Duration {
    let (numerator, denominator) = frame.delay().numer_denom_ms();
    Duration::from_secs_f64(f64::from(numerator) / f64::from(denominator) / 1000.0)
        .max(Duration::from_millis(20))
}

pub(crate) fn texture(image: &RgbaImage) -> Pixels {
    let longest = image.width().max(image.height());
    if longest <= PREVIEW_SIZE {
        return Pixels::clone_from_slice(image.as_raw(), image.width(), image.height());
    }
    let scale = f64::from(PREVIEW_SIZE) / f64::from(longest);
    let reduced = resize(
        image,
        (f64::from(image.width()) * scale).round().max(1.0) as u32,
        (f64::from(image.height()) * scale).round().max(1.0) as u32,
        FilterType::Triangle,
    );
    Pixels::clone_from_slice(reduced.as_raw(), reduced.width(), reduced.height())
}

fn still_preview(image: &DynamicImage) -> Pixels {
    if image.width().max(image.height()) > PREVIEW_SIZE {
        return texture(&image.thumbnail(PREVIEW_SIZE, PREVIEW_SIZE).to_rgba8());
    }
    texture(&image.to_rgba8())
}

fn first_frame(format: AnimationFormat, path: &Path) -> Result<Pixels> {
    let frame = format
        .frames(path)?
        .next()
        .ok_or("This animation has no frames.")??;
    Ok(texture(frame.buffer()))
}

fn read_still(path: &Path, format: ImageFormat) -> Result<(DynamicImage, Option<Vec<u8>>)> {
    let reader = || -> std::io::Result<_> { Ok(BufReader::new(File::open(path)?)) };
    let mut decoder: Box<dyn ImageDecoder> = match format {
        ImageFormat::Jpeg => Box::new(image::codecs::jpeg::JpegDecoder::new(reader()?)?),
        ImageFormat::Png => {
            let decoder = png::PngDecoder::with_limits(reader()?, limits())?;
            if decoder.is_apng()? {
                return Err("Choose a GIF or WebP to preview animations.".into());
            }
            Box::new(decoder)
        }
        ImageFormat::WebP => Box::new(decode_webp(path)?),
        _ => return Err("Choose a JPEG, PNG, WebP or GIF.".into()),
    };
    decoder.set_limits(limits())?;
    if decoder.total_bytes() > limits().max_alloc.unwrap_or(u64::MAX) {
        return Err("The image is too large to preview.".into());
    }
    let profile = decoder.icc_profile()?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok((image, profile))
}

impl Source {
    pub(crate) fn local_path(&self) -> Option<&Path> {
        self.local_path.as_deref()
    }

    pub fn load(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        Self::read(&path, None)
    }

    pub fn load_download(path: &Path, name: &str) -> Result<Self> {
        Self::read(path, Some(name))
    }

    fn read(path: &Path, link_name: Option<&str>) -> Result<Self> {
        let metadata = path.metadata()?;
        if !metadata.is_file() {
            return Err("Choose a file.".into());
        }
        let format = ImageReader::open(path)?
            .with_guessed_format()?
            .format()
            .filter(|format| {
                matches!(
                    format,
                    ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP | ImageFormat::Gif
                )
            })
            .ok_or("This file is not a supported image. Choose a JPEG, PNG, WebP or GIF.")?;
        let name = if let Some(name) = link_name {
            let sanitized: String = name
                .chars()
                .map(|ch| {
                    if ch.is_control() || "<>:\"/\\|?*".contains(ch) {
                        '_'
                    } else {
                        ch
                    }
                })
                .take(100)
                .collect();
            let trimmed = sanitized.trim_matches(['.', ' ']);
            let mut name = PathBuf::from(if trimmed.is_empty() {
                "Linked image"
            } else {
                trimmed
            });
            name.set_extension(format.extensions_str()[0]);
            name.into_os_string()
        } else {
            path.file_name().unwrap_or_default().to_owned()
        };
        let animation = match format {
            ImageFormat::Gif => Some(AnimationFormat::Gif),
            ImageFormat::WebP if decode_webp(path)?.has_animation() => Some(AnimationFormat::WebP),
            _ => None,
        };
        let (media, original, bytes) = if let Some(animation) = animation {
            // Both the looping preview and the encoder see the exact file that was picked.
            let mut snapshot = NamedTempFile::new()?;
            let bytes = std::io::copy(&mut File::open(path)?, &mut snapshot)?;
            let first = first_frame(animation, snapshot.path())?;
            (Media::Animation(snapshot, animation), first, bytes)
        } else {
            let (image, profile) = read_still(path, format)?;
            let original = still_preview(&image);
            (
                Media::Still {
                    image,
                    format,
                    profile,
                },
                original,
                metadata.len(),
            )
        };
        Ok(Self {
            local_path: link_name.is_none().then(|| path.to_owned()),
            name,
            bytes,
            original,
            media,
        })
    }

    pub fn animation_frames(&self) -> Result<Frames<'static>> {
        match &self.media {
            Media::Animation(file, format) => format.frames(file.path()),
            Media::Still { .. } => Err("This image is not animated.".into()),
        }
    }

    pub fn is_animated(&self) -> bool {
        matches!(&self.media, Media::Animation(..))
    }

    pub fn compress(&self, quality: u8, edits: Edits, stop: &AtomicBool) -> Result<Preview> {
        let quality = quality.clamp(1, 100);
        let mut file = NamedTempFile::new()?;
        let (extension, image) = match &self.media {
            Media::Still {
                image,
                format,
                profile,
            } => {
                let edited = if edits.active() {
                    let operation = edits.prepare(image.width(), image.height(), &self.original)?;
                    Some(DynamicImage::ImageRgba8(operation.apply(image.to_rgba8())))
                } else {
                    None
                };
                let image = edited.as_ref().unwrap_or(image);
                let format = if edits.removes_background() && *format == ImageFormat::Jpeg {
                    ImageFormat::Png
                } else {
                    *format
                };
                let extension =
                    encode_still(image, format, profile.as_deref(), quality, &mut file)?;
                let (decoded, _) = read_still(file.path(), format)?;
                (extension, still_preview(&decoded))
            }
            Media::Animation(source, format) => {
                let encode = match format {
                    AnimationFormat::Gif => encode_gif,
                    AnimationFormat::WebP => encode_animated_webp,
                };
                encode(
                    source.path(),
                    quality,
                    &mut file,
                    stop,
                    &edits,
                    &self.original,
                )?;
                (format.extension(), first_frame(*format, file.path())?)
            }
        };
        if stop.load(Ordering::Relaxed) {
            return Err("Compression cancelled.".into());
        }
        let bytes = file.as_file().metadata()?.len();
        Ok(Preview {
            bytes,
            quality,
            edits,
            image,
            file,
            extension,
        })
    }
}

impl Preview {
    pub fn animation_frames(&self) -> Result<Frames<'static>> {
        let format = match self.extension {
            "gif" => AnimationFormat::Gif,
            "webp" => AnimationFormat::WebP,
            _ => return Err("The preview is not animated.".into()),
        };
        format.frames(self.file.path())
    }

    pub fn save_copy(&self, source: &Source, settings: Settings) -> Result<PathBuf> {
        let collision = settings.collision;
        let fallback;
        let path = if let Some(path) = &source.local_path {
            path
        } else {
            let base = match &settings.destination {
                crate::settings::Destination::Custom(path) => path.clone(),
                _ => crate::compression_links::downloads()?,
            };
            fallback = base.join(&source.name);
            &fallback
        };
        let stem = settings.image_stem(Path::new(&source.name).file_stem().unwrap_or_default());
        let directory = OutputDirectories::new(settings).for_input(path)?;
        std::fs::create_dir_all(&directory)?;
        let mut temporary = NamedTempFile::new_in(&directory)?;
        std::io::copy(&mut self.file.reopen()?, &mut temporary)?;
        temporary.as_file().sync_all()?;
        publish(temporary, &directory, &stem, self.extension, collision).map_err(
            |error| match error {
                ConversionError::Skipped => {
                    "A compressed copy with this name already exists.".into()
                }
                ConversionError::Cancelled => "Saving cancelled.".into(),
                ConversionError::Failed(message) => message.into(),
            },
        )
    }
}

fn encode_still(
    image: &DynamicImage,
    format: ImageFormat,
    profile: Option<&[u8]>,
    quality: u8,
    file: &mut NamedTempFile,
) -> Result<&'static str> {
    let mut writer = BufWriter::new(file);
    let extension = match format {
        ImageFormat::Jpeg => {
            let rgb = image.to_rgb8();
            let mut encoder = JpegEncoder::new_with_quality(&mut writer, quality);
            if let Some(profile) = profile {
                encoder.set_icc_profile(profile.to_vec())?;
            }
            encoder.write_image(
                &rgb,
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )?;
            writer.flush()?;
            return Ok("jpg");
        }
        ImageFormat::Png => "png",
        ImageFormat::WebP => "webp",
        _ => return Err("Unsupported image format.".into()),
    };
    // At 100 the PNG encoder also retains the original bit depth. Lower settings
    // reduce color detail while leaving the alpha channel intact.
    let adjusted = (quality < 100).then(|| {
        let mut rgb = image.to_rgba8();
        reduce_colors(&mut rgb, quality);
        DynamicImage::ImageRgba8(rgb)
    });
    let image = adjusted.as_ref().unwrap_or(image);
    let data = image.as_bytes();
    let color = image.color().into();
    if format == ImageFormat::Png {
        let mut encoder = png::PngEncoder::new_with_quality(
            &mut writer,
            png::CompressionType::Best,
            png::FilterType::Adaptive,
        );
        if let Some(profile) = profile {
            encoder.set_icc_profile(profile.to_vec())?;
        }
        encoder.write_image(data, image.width(), image.height(), color)?;
    } else {
        let mut encoder = webp::WebPEncoder::new_lossless(&mut writer);
        if let Some(profile) = profile {
            encoder.set_icc_profile(profile.to_vec())?;
        }
        encoder.write_image(data, image.width(), image.height(), color)?;
    }
    writer.flush()?;
    Ok(extension)
}

fn reduce_colors(image: &mut RgbaImage, quality: u8) {
    if quality == 100 {
        return;
    }
    let steps = 8 + u32::from(quality) * 247 / 100;
    for pixel in image.pixels_mut() {
        for value in &mut pixel.0[..3] {
            let bucket = (u32::from(*value) * steps + 127) / 255;
            *value = ((bucket * 255 + steps / 2) / steps) as u8;
        }
    }
}

fn animation_dimensions(width: u32, height: u32, quality: u8) -> (u32, u32) {
    // At the high end preserve the source grid and let quality adjust only the palette.
    // Resampling nearly full-size animations can introduce many new colors before 100%.
    let scale = 4500 + u32::from(quality.min(95)) * 5500 / 95;
    (
        ((width * scale + 5000) / 10000).max(1),
        ((height * scale + 5000) / 10000).max(1),
    )
}

fn resize_frame(frame: RgbaImage, width: u32, height: u32) -> RgbaImage {
    if frame.dimensions() == (width, height) {
        frame
    } else {
        resize(&frame, width, height, FilterType::Triangle)
    }
}

fn resized_frames(
    frames: Frames<'static>,
    width: u32,
    height: u32,
) -> impl Iterator<Item = image::ImageResult<Frame>> {
    frames.map(move |frame| {
        let frame = frame?;
        let delay = frame.delay();
        let pixels = resize_frame(frame.into_buffer(), width, height);
        Ok(Frame::from_parts(pixels, 0, 0, delay))
    })
}

fn encode_animated_webp(
    path: &Path,
    quality: u8,
    output: &mut NamedTempFile,
    stop: &AtomicBool,
    edits: &Edits,
    first_frame: &Pixels,
) -> Result<()> {
    let mut decoder = decode_webp(path)?;
    let (width, height) = decoder.dimensions();
    let (width, height) = animation_dimensions(width, height, quality);
    let operation = edits.prepare(width, height, first_frame)?;
    let profile = decoder.icc_profile()?;
    let loops = match decoder.loop_count() {
        LoopCount::Infinite => 0,
        LoopCount::Finite(count) => u16::try_from(count.get())?,
    };
    let mut writer = webp_animation::Encoder::new(
        BufWriter::new(output.reopen()?),
        width,
        operation.output_height(height),
        loops,
        profile.as_deref(),
    )?;
    let mut previous = None;
    for frame in resized_frames(decoder.into_frames(), width, height) {
        if stop.load(Ordering::Relaxed) {
            return Err("Compression cancelled.".into());
        }
        let frame = frame?;
        let (milliseconds, denominator) = frame.delay().numer_denom_ms();
        let pixels = operation.apply(frame.into_buffer());
        let duration = milliseconds / denominator;
        if let Some(old) = &previous {
            let (left, top, right, bottom) =
                changed_rectangle(&pixels, old).unwrap_or((0, 0, 1, 1));
            // WebP stores frame offsets in two-pixel units.
            let (x, y) = (left & !1, top & !1);
            let region = image::imageops::crop_imm(&pixels, x, y, right - x, bottom - y).to_image();
            writer.frame(&region, x, y, duration, quality)?;
        } else {
            writer.frame(&pixels, 0, 0, duration, quality)?;
        }
        // Lossy frames use the entire canvas to avoid visible boundaries between patches.
        previous = (quality == 100).then_some(pixels);
    }
    writer.finish()?;
    Ok(())
}

fn encode_gif(
    path: &Path,
    quality: u8,
    output: &mut NamedTempFile,
    stop: &AtomicBool,
    edits: &Edits,
    first_frame: &Pixels,
) -> Result<()> {
    let mut header = gif::DecodeOptions::new().read_info(BufReader::new(File::open(path)?))?;
    header.next_frame_info()?.ok_or("This GIF has no frames.")?;
    let repeat = header.repeat();
    let decoder = decode_gif(path)?;
    let (width, height) = decoder.dimensions();
    let (width, height) = animation_dimensions(width, height, quality);
    let operation = edits.prepare(width, height, first_frame)?;
    let output_height = operation.output_height(height) as u16;
    // Keep adjacent slider values close in palette size as well as resolution.
    let colors = 31 + usize::from(quality) * 224 / 100;
    let mut writer = BufWriter::new(output.reopen()?);
    writer.rewind()?;
    {
        let mut encoder = gif::Encoder::new(
            &mut writer,
            width as u16,
            output_height,
            &[0, 0, 0, 0, 0, 0],
        )?;
        if repeat != gif::Repeat::Finite(0) {
            encoder.set_repeat(repeat)?;
        }
        let mut frames = resized_frames(decoder.into_frames(), width, height).peekable();
        let mut retained = None;
        while let Some(frame) = frames.next() {
            if stop.load(Ordering::Relaxed) {
                return Err("Compression cancelled.".into());
            }
            let frame = frame?;
            let (num, den) = frame.delay().numer_denom_ms();
            let delay = (f64::from(num) / f64::from(den) / 10.0).round() as u16;
            let image = frame.into_buffer();
            // Transparent source frames need a clean canvas. For opaque runs,
            // send only changed pixels and keep the previous canvas in the GIF.
            let keep = !edits.removes_background()
                && image.pixels().all(|pixel| pixel[3] == 255)
                && matches!(frames.peek(), Some(Ok(next)) if next.buffer().pixels().all(|pixel| pixel[3] == 255));
            let image = operation.apply(image);
            let previous = if keep { retained.as_ref() } else { None };
            let mut frame = gif_frame(&image, previous, colors);
            frame.delay = delay;
            frame.dispose = if keep {
                gif::DisposalMethod::Keep
            } else {
                gif::DisposalMethod::Background
            };
            encoder.write_frame(&frame)?;
            retained = keep.then_some(image);
        }
        encoder.into_inner()?;
    }
    writer.flush()?;
    Ok(())
}

fn changed_rectangle(image: &RgbaImage, previous: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    let (mut left, mut top) = image.dimensions();
    let (mut right, mut bottom) = (0, 0);
    for (x, y, pixel) in image.enumerate_pixels() {
        if pixel != previous.get_pixel(x, y) {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    (right != 0).then_some((left, top, right, bottom))
}

fn gif_frame(
    image: &RgbaImage,
    previous: Option<&RgbaImage>,
    colors: usize,
) -> gif::Frame<'static> {
    let (left, top, width, height) = if let Some(previous) = previous {
        let Some((left, top, right, bottom)) = changed_rectangle(image, previous) else {
            return gif::Frame::from_palette_pixels(1, 1, [0], vec![0, 0, 0, 0, 0, 0], Some(0));
        };
        (left, top, right - left, bottom - top)
    } else {
        (0, 0, image.width(), image.height())
    };
    let mut tile = image::imageops::crop_imm(image, left, top, width, height).to_image();
    if let Some(previous) = previous {
        for (x, y, pixel) in tile.enumerate_pixels_mut() {
            if pixel == previous.get_pixel(left + x, top + y) {
                pixel[3] = 0;
            }
        }
    }
    let (indices, palette) = gif_palette(&tile, colors);
    let mut frame =
        gif::Frame::from_palette_pixels(width as u16, height as u16, indices, palette, Some(0));
    frame.left = left as u16;
    frame.top = top as u16;
    frame
}

fn gif_palette(tile: &RgbaImage, colors: usize) -> (Vec<u8>, Vec<u8>) {
    let mut palette = vec![0, 0, 0];
    let mut indices = Vec::with_capacity((tile.width() * tile.height()) as usize);
    let mut lookup = HashMap::with_capacity(colors);
    for pixel in tile.pixels() {
        if pixel[3] < 128 {
            indices.push(0);
            continue;
        }
        let rgb = [pixel[0], pixel[1], pixel[2]];
        let next = lookup.len() + 1;
        let index = *lookup.entry(rgb).or_insert_with(|| {
            palette.extend_from_slice(&rgb);
            next.min(255) as u8
        });
        if lookup.len() > colors {
            break;
        }
        indices.push(index);
    }
    if lookup.len() <= colors {
        return (indices, palette);
    }

    let training: Vec<u8> = tile
        .pixels()
        .filter(|pixel| pixel[3] >= 128)
        .step_by(4)
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
        .collect();
    let quantizer = color_quant::NeuQuant::new(4, colors, &training);
    palette.truncate(3);
    palette.extend(quantizer.color_map_rgb());
    indices.clear();
    indices.extend(tile.pixels().map(|pixel| {
        if pixel[3] < 128 {
            0
        } else {
            1 + quantizer.index_of(&[pixel[0], pixel[1], pixel[2], 255]) as u8
        }
    }));
    (indices, palette)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animated_webp_caption_preserves_frames_timing_transparency_and_loop_count() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("caption.webp");
        let original = RgbaImage::from_pixel(112, 52, image::Rgba([90, 45, 28, 255]));
        let mut cleared = original.clone();
        cleared.put_pixel(13, 9, image::Rgba([0, 0, 0, 0]));
        let images = [&original, &cleared, &cleared];
        let delays = [120, 75, 260];
        let mut encoder =
            webp_animation::Encoder::new(File::create(&path).unwrap(), 112, 52, 4, None).unwrap();
        for (frame, duration) in images.into_iter().zip(delays) {
            encoder.frame(frame, 0, 0, duration, 100).unwrap();
        }
        encoder.finish().unwrap();

        let source = Source::load(&path).unwrap();
        assert!(source.is_animated());
        let options = crate::ToolOptions {
            caption: true,
            text: "WebP caption".into(),
            band_height: 50,
            font_size: 24,
            ..crate::image_tools::defaults()
        };
        let preview = source
            .compress(
                100,
                Edits::from_options(&options).unwrap(),
                &AtomicBool::new(false),
            )
            .unwrap();
        let saved = preview.save_copy(&source, Settings::default()).unwrap();
        assert_eq!(saved.extension().unwrap(), "webp");
        let decoder = decode_webp(&saved).unwrap();
        assert!(matches!(decoder.loop_count(), LoopCount::Finite(count) if count.get() == 4));
        let frames = decoder.into_frames().collect_frames().unwrap();
        assert_eq!(frames.len(), delays.len());
        for ((frame, reference), duration) in frames.iter().zip(images).zip(delays) {
            assert_eq!(frame.delay().numer_denom_ms(), (duration, 1));
            let frame = frame.buffer();
            assert_eq!(frame.dimensions(), (112, 78));
            assert_eq!(
                &image::imageops::crop_imm(frame, 0, 26, 112, 52).to_image(),
                reference
            );
            assert!(frame.rows().take(26).flatten().any(|pixel| pixel[0] < 48));
            assert_eq!(frame.get_pixel(0, 0).0, [255; 4]);
        }
        let lossy = source
            .compress(
                95,
                Edits::from_options(&options).unwrap(),
                &AtomicBool::new(false),
            )
            .unwrap();
        let frames = lossy.animation_frames().unwrap().collect_frames().unwrap();
        assert_eq!(frames.len(), delays.len());
        for (frame, duration) in frames.iter().zip(delays) {
            assert_eq!(frame.delay().numer_denom_ms(), (duration, 1));
            assert!(
                frame
                    .buffer()
                    .rows()
                    .take(26)
                    .flatten()
                    .any(|pixel| pixel[0] < 48)
            );
        }
        assert_eq!(frames[0].buffer().get_pixel(13, 35)[3], 255);
        assert_eq!(frames[1].buffer().get_pixel(13, 35)[3], 0);
    }

    #[test]
    fn gif_preview_keeps_all_frames_timing_transparency_and_loop_count() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("animation.gif");
        let palette = [0, 0, 0, 225, 22, 38, 21, 229, 59, 5, 65, 227];
        {
            let mut gif =
                gif::Encoder::new(File::create(&path).unwrap(), 48, 32, &palette).unwrap();
            gif.set_repeat(gif::Repeat::Finite(3)).unwrap();
            for (index, delay) in [5, 19, 62, 13].into_iter().enumerate() {
                let mut pixels = vec![0; 48 * 32];
                let lit = (index + 1).min(3) as u8;
                for row in &mut pixels.as_chunks_mut::<48>().0[4..28] {
                    row[5..43].fill(lit);
                }
                let mut frame = gif::Frame::from_indexed_pixels(48, 32, pixels, Some(0));
                frame.delay = delay;
                frame.dispose = gif::DisposalMethod::Background;
                gif.write_frame(&frame).unwrap();
            }
        }
        let source_bytes = std::fs::read(&path).unwrap();
        let source = Source::load(&path).unwrap();
        let preview = source
            .compress(62, Edits::default(), &AtomicBool::new(false))
            .unwrap();
        let mut gif = gif::DecodeOptions::new()
            .read_info(preview.file.reopen().unwrap())
            .unwrap();
        let mut delays = Vec::new();
        while let Some(frame) = gif.read_next_frame().unwrap() {
            delays.push(frame.delay);
            assert_eq!(frame.transparent, Some(0));
            assert_eq!(frame.buffer[0], 0);
            let center = usize::from(frame.height / 2) * usize::from(frame.width)
                + usize::from(frame.width / 2);
            assert_ne!(frame.buffer[center], 0);
        }
        assert_eq!(delays, [5, 19, 62, 13]);
        assert_eq!(gif.repeat(), gif::Repeat::Finite(3));
        let saved = preview.save_copy(&source, Settings::default()).unwrap();
        assert_eq!(
            std::fs::read(saved).unwrap(),
            std::fs::read(preview.file.path()).unwrap()
        );
        assert_eq!(std::fs::read(&path).unwrap(), source_bytes);
    }

    #[test]
    fn still_png_preview_keeps_dimensions_and_alpha() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sample.png");
        let pixels = RgbaImage::from_fn(29, 13, |x, y| {
            image::Rgba([x as u8 * 8, y as u8 * 19, 143, 111])
        });
        pixels.save(&path).unwrap();
        let source = Source::load(&path).unwrap();
        let preview = source
            .compress(37, Edits::default(), &AtomicBool::new(false))
            .unwrap();
        assert_eq!((preview.image.width(), preview.image.height()), (29, 13));
        assert!(preview.image.as_slice().iter().all(|pixel| pixel.a == 111));
    }

    #[test]
    fn gif_deltas_decode_correctly_before_a_transparent_frame() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("delta.gif");
        {
            let mut gif = gif::Encoder::new(
                File::create(&path).unwrap(),
                24,
                16,
                &[0, 0, 0, 255, 0, 0, 0, 255, 0],
            )
            .unwrap();
            for index in 0..4 {
                let mut pixels = vec![if index == 3 { 0 } else { 1 }; 24 * 16];
                pixels[30 + index] = 2;
                let mut frame = gif::Frame::from_indexed_pixels(24, 16, pixels, Some(0));
                frame.delay = 11;
                frame.dispose = gif::DisposalMethod::Background;
                gif.write_frame(&frame).unwrap();
            }
        }
        let source = Source::load(&path).unwrap();
        let preview = source
            .compress(100, Edits::default(), &AtomicBool::new(false))
            .unwrap();
        let mut raw = gif::DecodeOptions::new()
            .read_info(preview.file.reopen().unwrap())
            .unwrap();
        assert_eq!(raw.read_next_frame().unwrap().unwrap().width, 24);
        assert!(raw.read_next_frame().unwrap().unwrap().width < 24);
        let reference = decode_gif(&path)
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        let compressed = decode_gif(preview.file.path())
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(reference.len(), compressed.len());
        for (reference, compressed) in reference.iter().zip(&compressed) {
            assert_eq!(reference.buffer(), compressed.buffer());
        }
    }
}
