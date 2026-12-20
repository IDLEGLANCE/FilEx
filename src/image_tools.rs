use crate::compression::Pixels;
use crate::conversion::system_fonts;
use crate::{ColorCoordinates, ToolOptions};
use image::RgbaImage;
use resvg::{tiny_skia, usvg};
use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;

type Rgb = [u8; 3];
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Edits {
    caption: Option<Caption>,
    background: Option<Background>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Caption {
    text: String,
    family: String,
    size: u32,
    height: u32,
    align: i32,
    bottom: bool,
    ink: Rgb,
    paper: Rgb,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Background {
    key: Option<Rgb>,
    tolerance: u8,
}

pub(crate) fn defaults() -> ToolOptions {
    ToolOptions {
        caption: false,
        text: "".into(),
        font: "Segoe UI".into(),
        font_index: 0,
        font_size: 9,
        band_height: 24,
        alignment: 1,
        bottom: false,
        text_color: "#000000".into(),
        band_color: "#FFFFFF".into(),
        remove_background: false,
        key_color: "".into(),
        tolerance: 20,
        compress: false,
        quality: 80,
    }
}

pub(crate) fn font_families() -> Vec<slint::SharedString> {
    let fonts = system_fonts();
    let names = fonts
        .faces()
        .filter_map(|face| face.families.first().map(|(name, _)| name.as_str()))
        .collect::<BTreeSet<_>>();
    // Keep the default easy to find, then show all other installed families.
    std::iter::once("Segoe UI")
        .chain(names.into_iter().filter(|name| *name != "Segoe UI"))
        .map(Into::into)
        .collect()
}

fn parse_color(text: &str) -> Option<Rgb> {
    let text = text.trim();
    let hex = text.strip_prefix('#').unwrap_or(text);
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let packed = u32::from_str_radix(hex, 16).ok()?;
    let [_, r, g, b] = packed.to_be_bytes();
    Some([r, g, b])
}

pub(crate) fn normalize_color(text: &str) -> Option<String> {
    let [red, green, blue] = parse_color(text)?;
    Some(format!("#{red:02X}{green:02X}{blue:02X}"))
}

pub(crate) fn color_swatch(text: &str) -> slint::Color {
    parse_color(text).map_or_else(
        || slint::Color::from_rgb_u8(53, 53, 53),
        |[r, g, b]| slint::Color::from_rgb_u8(r, g, b),
    )
}

pub(crate) fn read_color(text: &str) -> ColorCoordinates {
    let Some([r, g, b]) = parse_color(text) else {
        return ColorCoordinates {
            hue: 0.0,
            saturation: 0.0,
            brightness: 1.0,
            valid: false,
        };
    };
    let color = slint::Color::from_rgb_u8(r, g, b).to_hsva();
    ColorCoordinates {
        hue: color.hue,
        saturation: color.saturation,
        brightness: color.value,
        valid: true,
    }
}

pub(crate) fn format_color(coordinates: ColorCoordinates) -> slint::SharedString {
    let color = slint::Color::from_hsva(
        coordinates.hue.rem_euclid(360.0),
        coordinates.saturation.clamp(0.0, 1.0),
        coordinates.brightness.clamp(0.0, 1.0),
        1.0,
    );
    format!(
        "#{:02X}{:02X}{:02X}",
        color.red(),
        color.green(),
        color.blue()
    )
    .into()
}

impl Edits {
    pub(crate) fn from_options(options: &ToolOptions) -> Result<Self> {
        let caption = if options.caption {
            let text = options.text.trim();
            if text.is_empty() || text.chars().count() > 500 {
                return Err("Enter a caption with between 1 and 500 characters.".into());
            }
            Some(Caption {
                text: text.into(),
                family: options.font.to_string(),
                size: options.font_size.clamp(3, 25) as u32,
                height: options.band_height.clamp(5, 65) as u32,
                align: options.alignment.clamp(0, 2),
                bottom: options.bottom,
                ink: parse_color(&options.text_color)
                    .ok_or("Enter a text color such as #000000.")?,
                paper: parse_color(&options.band_color)
                    .ok_or("Enter a background color such as #FFFFFF.")?,
            })
        } else {
            None
        };
        let background = if options.remove_background {
            let key = if options.key_color.trim().is_empty() {
                None
            } else {
                Some(parse_color(&options.key_color).ok_or(
                    "Enter a background color such as #FFFFFF, or leave it blank for Auto.",
                )?)
            };
            Some(Background {
                key,
                tolerance: options.tolerance.clamp(0, 100) as u8,
            })
        } else {
            None
        };
        Ok(Self {
            caption,
            background,
        })
    }

    pub(crate) fn active(&self) -> bool {
        self.caption.is_some() || self.background.is_some()
    }

    /// Names of the active tools, for the history.
    pub(crate) fn summary(&self) -> Vec<String> {
        let mut tools = Vec::new();
        if self.caption.is_some() {
            tools.push("Caption".to_owned());
        }
        if self.background.is_some() {
            tools.push("Background removed".to_owned());
        }
        tools
    }

    pub(crate) fn removes_background(&self) -> bool {
        self.background.is_some()
    }

    pub(crate) fn prepare(
        &self,
        width: u32,
        height: u32,
        first_frame: &Pixels,
    ) -> Result<PreparedEdits> {
        let band = self
            .caption
            .as_ref()
            .map(|caption| caption.render(width, height))
            .transpose()?;
        let background = self.background.as_ref().map(|background| {
            (
                background.key.unwrap_or_else(|| edge_color(first_frame)),
                background.tolerance,
            )
        });
        Ok(PreparedEdits {
            band,
            background,
            bottom: self.caption.as_ref().is_some_and(|caption| caption.bottom),
        })
    }
}

pub(crate) struct PreparedEdits {
    band: Option<RgbaImage>,
    background: Option<(Rgb, u8)>,
    bottom: bool,
}

impl PreparedEdits {
    pub(crate) fn output_height(&self, input_height: u32) -> u32 {
        input_height + self.band.as_ref().map_or(0, RgbaImage::height)
    }

    pub(crate) fn apply(&self, mut frame: RgbaImage) -> RgbaImage {
        if let Some((key, tolerance)) = self.background {
            remove_edge_background(&mut frame, key, tolerance);
        }
        let Some(band) = &self.band else {
            return frame;
        };
        let height = self.output_height(frame.height());
        let mut result = RgbaImage::new(frame.width(), height);
        let (band_y, frame_y) = if self.bottom {
            (i64::from(frame.height()), 0)
        } else {
            (0, i64::from(band.height()))
        };
        image::imageops::replace(&mut result, &frame, 0, frame_y);
        image::imageops::replace(&mut result, band, 0, band_y);
        result
    }
}

fn color_distance(a: Rgb, b: Rgb) -> u8 {
    a[0].abs_diff(b[0])
        .max(a[1].abs_diff(b[1]))
        .max(a[2].abs_diff(b[2]))
}

fn edge_color(frame: &Pixels) -> Rgb {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    let pixels = frame.as_slice();
    let corners = [
        pixels[0],
        pixels[width - 1],
        pixels[(height - 1) * width],
        pixels[pixels.len() - 1],
    ];
    let neighbors = |color: &slint::Rgba8Pixel| {
        corners
            .iter()
            .filter(|other| {
                other.a >= 128
                    && color_distance([color.r, color.g, color.b], [other.r, other.g, other.b])
                        <= 24
            })
            .count()
    };
    let chosen = corners
        .iter()
        .rev()
        .filter(|color| color.a >= 128)
        .max_by_key(|color| neighbors(color))
        .unwrap_or(&corners[0]);
    [chosen.r, chosen.g, chosen.b]
}

fn remove_edge_background(frame: &mut RgbaImage, key: Rgb, tolerance: u8) {
    let (width, height) = (frame.width(), frame.height());
    let last = (height - 1) * width;
    let limit = (u16::from(tolerance) * 128 / 100) as u8;
    let pixels = frame.as_flat_samples_mut().samples;
    let mut pending = VecDeque::new();
    let mut seen = vec![false; (width * height) as usize];
    let mut visit = |index: u32, pending: &mut VecDeque<u32>| {
        let pixel = index as usize * 4;
        if !seen[index as usize]
            && (pixels[pixel + 3] == 0
                || color_distance([pixels[pixel], pixels[pixel + 1], pixels[pixel + 2]], key)
                    <= limit)
        {
            seen[index as usize] = true;
            pixels[pixel..pixel + 4].fill(0);
            pending.push_back(index);
        }
    };
    for x in 0..width {
        visit(x, &mut pending);
        visit(last + x, &mut pending);
    }
    for y in 1..height.saturating_sub(1) {
        visit(y * width, &mut pending);
        visit((y + 1) * width - 1, &mut pending);
    }
    while let Some(index) = pending.pop_front() {
        let x = index % width;
        if x > 0 {
            visit(index - 1, &mut pending);
        }
        if x + 1 < width {
            visit(index + 1, &mut pending);
        }
        if index >= width {
            visit(index - width, &mut pending);
        }
        if index < last {
            visit(index + width, &mut pending);
        }
    }
}

fn xml(text: &str) -> String {
    let mut safe = String::new();
    for character in text.chars() {
        match character {
            '&' => safe.push_str("&amp;"),
            '<' => safe.push_str("&lt;"),
            '>' => safe.push_str("&gt;"),
            '"' => safe.push_str("&quot;"),
            '\'' => safe.push_str("&apos;"),
            '\t' | '\r' | '\n' => safe.push(' '),
            c if !c.is_control() && c != '\u{fffe}' && c != '\u{ffff}' => safe.push(c),
            _ => {}
        }
    }
    safe
}

impl Caption {
    fn render(&self, width: u32, height: u32) -> Result<RgbaImage> {
        let band_height = (height * self.height / 100).max(1);
        if height + band_height > 16_384
            || u64::from(width) * u64::from(height + band_height) > 48_000_000
        {
            return Err("This image is too large for a caption at that height.".into());
        }
        let options = usvg::Options {
            fontdb: system_fonts(),
            ..Default::default()
        };
        let font = xml(&self.family);
        let [r, g, b] = self.ink;
        let size = (height as f32 * self.size as f32 / 100.0).max(1.0);
        let margin = (width.min(band_height) as f32 * 0.075).max(1.0);
        let max_width = (width as f32 - 2.0 * margin).max(1.0);
        let max_height = (band_height as f32 - 2.0 * margin).max(1.0);
        let anchor = ["start", "middle", "end"][self.align as usize];
        let x = match self.align {
            0 => 0.0,
            2 => max_width,
            _ => max_width / 2.0,
        };
        // Wrap at word boundaries, then fit the shaped text to the actual band.
        let line_capacity = (max_width / (size * 0.56)).max(1.0) as usize;
        let mut lines = Vec::<String>::new();
        let mut line = String::new();
        for word in self.text.split_whitespace() {
            if !line.is_empty() && line.chars().count() + word.chars().count() + 1 > line_capacity {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        if !line.is_empty() {
            lines.push(line);
        }
        let mut svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{band_height}\"><g fill=\"#{r:02x}{g:02x}{b:02x}\">",
        );
        for (index, line) in lines.iter().enumerate() {
            let y = size * (1.0 + index as f32 * 1.16);
            write!(
                svg,
                "<text x=\"{x}\" y=\"{y}\" text-anchor=\"{anchor}\" font-family=\"{font}\" font-size=\"{size}\">{}</text>",
                xml(line)
            )?;
        }
        svg.push_str("</g></svg>");
        let tree = usvg::Tree::from_str(&svg, &options)?;
        let mut pixmap =
            tiny_skia::Pixmap::new(width, band_height).ok_or("Could not allocate the caption.")?;
        let [r, g, b] = self.paper;
        pixmap.fill(tiny_skia::Color::from_rgba8(r, g, b, 255));
        if !tree.root().children().is_empty() {
            let bounds = tree.root().abs_bounding_box();
            let scale = (max_width / bounds.width().max(1.0))
                .min(max_height / bounds.height().max(1.0))
                .min(1.0);
            let text_width = bounds.width() * scale;
            let x = margin
                + match self.align {
                    0 => 0.0,
                    2 => max_width - text_width,
                    _ => (max_width - text_width) / 2.0,
                };
            let y = margin + (max_height - bounds.height() * scale) / 2.0;
            let transform = tiny_skia::Transform::from_scale(scale, scale)
                .post_translate(x - bounds.x() * scale, y - bounds.y() * scale);
            resvg::render(&tree, transform, &mut pixmap.as_mut());
        }
        RgbaImage::from_raw(width, band_height, pixmap.take())
            .ok_or_else(|| "Could not read the rendered caption.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compression::Source;
    use image::{AnimationDecoder, RgbImage, Rgba};
    use std::fs::File;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn caption_adds_the_chosen_band_to_every_gif_frame() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("caption.gif");
        let palette = [205, 20, 20, 24, 215, 72];
        {
            let mut gif =
                gif::Encoder::new(File::create(&path).unwrap(), 112, 52, &palette).unwrap();
            for (index, delay) in [(0, 12), (1, 25)] {
                let mut frame =
                    gif::Frame::from_indexed_pixels(112, 52, vec![index; 112 * 52], None);
                frame.delay = delay;
                gif.write_frame(&frame).unwrap();
            }
        }
        let mut options = defaults();
        options.caption = true;
        options.text = "A & <B>".into();
        options.bottom = true;
        options.band_height = 50;
        options.font_size = 24;
        options.band_color = "#E8E8E8".into();
        let edits = Edits::from_options(&options).unwrap();
        let preview = Source::load(&path)
            .unwrap()
            .compress(100, edits, &AtomicBool::new(false))
            .unwrap();
        let frames = crate::compression::decode_gif(preview.file.path())
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(frames.len(), 2);
        for (frame, (delay, color)) in frames
            .iter()
            .zip([(120, [205, 20, 20]), (250, [24, 215, 72])])
        {
            assert_eq!(frame.delay().numer_denom_ms(), (delay, 1));
            let frame = frame.buffer();
            assert_eq!(frame.dimensions(), (112, 78));
            assert_eq!(frame.get_pixel(0, 0).0[..3], color);
            assert_eq!(*frame.get_pixel(0, 77), Rgba([232, 232, 232, 255]));
            assert!(
                frame
                    .rows()
                    .skip(52)
                    .flatten()
                    .any(|pixel| pixel[0] < 48 && pixel[1] < 48 && pixel[2] < 48),
                "The caption band must contain rendered text."
            );
        }
    }

    #[test]
    fn background_removal_preserves_an_enclosed_color_and_exports_jpeg_as_png() {
        let mut image = RgbaImage::from_pixel(15, 15, Rgba([255, 255, 255, 255]));
        for y in 4..11 {
            for x in 4..11 {
                if x == 4 || x == 10 || y == 4 || y == 10 {
                    image.put_pixel(x, y, Rgba([0, 0, 0, 255]));
                }
            }
        }
        remove_edge_background(&mut image, [255, 255, 255], 0);
        assert_eq!(image.get_pixel(0, 0)[3], 0);
        assert_eq!(image.get_pixel(7, 7)[3], 255);

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("subject.jpg");
        RgbImage::from_fn(64, 64, |x, y| {
            image::Rgb(if (20..40).contains(&x) && (20..40).contains(&y) {
                [0, 0, 0]
            } else {
                [255; 3]
            })
        })
        .save(&path)
        .unwrap();
        let edits = Edits::from_options(&ToolOptions {
            remove_background: true,
            ..defaults()
        })
        .unwrap();
        let source = Source::load(&path).unwrap();
        let preview = source.compress(90, edits, &AtomicBool::new(false)).unwrap();
        let output = preview
            .save_copy(&source, crate::settings::Settings::default())
            .unwrap();
        assert_eq!(output.extension().unwrap(), "png");
        assert_eq!(preview.image.as_slice()[0].a, 0);
        assert_eq!(preview.image.as_slice()[32 * 64 + 32].a, 255);
    }
}
