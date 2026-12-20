use crate::GlassRegion;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

type Texture = SharedPixelBuffer<Rgba8Pixel>;

const DISTORTION: f32 = 2.0; // 100% in the former slider's range.

// Reuse a softly filtered copy of the scene so moving glass never re-blurs the whole window.
pub(crate) fn soften(source: &Texture) -> Texture {
    let width = source.width() / 2;
    let height = source.height() / 2;
    let mut buffer = Texture::new(width, height);
    let pitch = source.width() as usize;
    let input = source.as_slice();
    for (row, line) in buffer
        .make_mut_slice()
        .chunks_exact_mut(width as usize)
        .enumerate()
    {
        for (col, out) in line.iter_mut().enumerate() {
            let mut rgb = [0u32; 3];
            for (dy, wy) in [(-8, 1), (0, 2), (8, 1)] {
                let y = (row as i32 * 2 + dy).clamp(0, source.height() as i32 - 1) as usize;
                for (dx, wx) in [(-8, 1), (0, 2), (8, 1)] {
                    let x = (col as i32 * 2 + dx).clamp(0, source.width() as i32 - 1) as usize;
                    let pixel = input[y * pitch + x];
                    rgb[0] += u32::from(pixel.r) * wx * wy;
                    rgb[1] += u32::from(pixel.g) * wx * wy;
                    rgb[2] += u32::from(pixel.b) * wx * wy;
                }
            }
            *out = Rgba8Pixel::new(
                (rgb[0] / 16) as u8,
                (rgb[1] / 16) as u8,
                (rgb[2] / 16) as u8,
                255,
            );
        }
    }
    buffer
}

fn sample(texture: &Texture, u: f32, v: f32) -> [f32; 3] {
    let pitch = texture.width() as usize;
    let last_y = texture.height() as usize - 1;
    let x = (u * pitch as f32 - 0.5).clamp(0.0, (pitch - 1) as f32);
    let y = (v * texture.height() as f32 - 0.5).clamp(0.0, last_y as f32);
    let (left, top) = (x as usize, y as usize);
    let (right, bottom) = ((left + 1).min(pitch - 1), (top + 1).min(last_y));
    let (fx, fy) = (x.fract(), y.fract());
    let pixels = texture.as_slice();
    let corners = [
        pixels[top * pitch + left],
        pixels[top * pitch + right],
        pixels[bottom * pitch + left],
        pixels[bottom * pitch + right],
    ];
    let weights = [
        (1.0 - fx) * (1.0 - fy),
        fx * (1.0 - fy),
        (1.0 - fx) * fy,
        fx * fy,
    ];
    let mut color = [0.0; 3];
    for (pixel, weight) in corners.into_iter().zip(weights) {
        color[0] += f32::from(pixel.r) * weight;
        color[1] += f32::from(pixel.g) * weight;
        color[2] += f32::from(pixel.b) * weight;
    }
    color
}

// Signed distance and outward normal of the rounded rectangle's optical surface.
fn contour(x: f32, y: f32, half_width: f32, half_height: f32, radius: f32) -> (f32, f32, f32) {
    let dx = x.abs() - half_width + radius;
    let dy = y.abs() - half_height + radius;
    if dx > 0.0 && dy > 0.0 {
        let length = (dx * dx + dy * dy).sqrt();
        (
            length - radius,
            x.signum() * dx / length,
            y.signum() * dy / length,
        )
    } else if dx > dy {
        (dx - radius, x.signum(), 0.0)
    } else {
        (dy - radius, 0.0, y.signum())
    }
}

pub(crate) fn lens(
    sharp: &Texture,
    soft: &Texture,
    region: GlassRegion,
    view_width: f32,
    view_height: f32,
    pixel_budget: f32,
) -> Image {
    if region.width <= 0.0 || region.height <= 0.0 || view_width <= 0.0 || view_height <= 0.0 {
        return Image::default();
    }
    // Keep broad panels inexpensive while preserving narrow moving highlights at full resolution.
    let scale = (pixel_budget / (region.width * region.height))
        .sqrt()
        .min(1.0);
    let width = (region.width * scale).ceil() as u32;
    let height = (region.height * scale).ceil() as u32;
    let step_x = region.width / width as f32;
    let step_y = region.height / height as f32;
    let (half_width, half_height) = (region.width / 2.0, region.height / 2.0);
    let radius = region.radius.min(half_width.min(half_height));
    let bevel_width = (half_height * 0.74).clamp(4.0, 18.0);
    let magnification = 1.0 - 0.02 * DISTORTION;
    let mut buffer = Texture::new(width, height);
    for (row, line) in buffer
        .make_mut_slice()
        .chunks_exact_mut(width as usize)
        .enumerate()
    {
        let y = (row as f32 + 0.5) * step_y - half_height;
        for (col, out) in line.iter_mut().enumerate() {
            let x = (col as f32 + 0.5) * step_x - half_width;
            let (distance, normal_x, normal_y) = contour(x, y, half_width, half_height, radius);
            // Broad panels get one full-resolution clip in Slint.
            let alpha = if region.clip_optics {
                1.0
            } else {
                (0.5 - distance * scale).clamp(0.0, 1.0)
            };
            if alpha == 0.0 {
                continue;
            }
            let bevel = (1.0 + distance.min(0.0) / bevel_width).clamp(0.0, 1.0);
            let displacement = bevel * bevel * region.bend * DISTORTION;
            let u =
                (region.x + half_width + x * magnification - normal_x * displacement) / view_width;
            let v = (region.y + half_height + y * magnification - normal_y * displacement)
                / view_height;
            let base = sample(sharp, u, v);
            // One softened texture is the former 50% blur setting.
            let blurred = sample(soft, u, v);
            let haze = region.haze * (1.0 - bevel * 0.72);
            let reflected = if region.clip_optics {
                0.0
            } else {
                bevel.powi(3) * (-normal_y * 0.8 - normal_x * 0.35).abs() * 18.0
            };
            let channel =
                |i: usize| (base[i] + (blurred[i] - base[i]) * haze + reflected).min(255.0) as u8;
            *out = Rgba8Pixel::new(channel(0), channel(1), channel(2), (alpha * 255.0) as u8);
        }
    }
    Image::from_rgba8(buffer)
}

/// Render just the moving lens. The original remains a separate, sharp layer.
pub(crate) fn preview_wave(source: Image, phase: f32) -> Image {
    let Some(source) = source.to_rgba8() else {
        return Image::default();
    };
    if source.width() == 0 || source.height() == 0 {
        return Image::default();
    }
    let scale = (110_000.0 / (source.width() as f32 * source.height() as f32))
        .sqrt()
        .min(1.0);
    let width = (source.width() as f32 * scale).ceil() as u32;
    let height = (source.height() as f32 * scale).ceil() as u32;
    let mut output = Texture::new(width, height);
    let phase = phase.clamp(0.0, 1.0);
    let travel = phase - 0.06 * (phase * std::f32::consts::TAU).sin();
    let center = -0.12 + travel * 1.23;
    let envelope = (phase * 9.0).clamp(0.0, 1.0) * ((1.0 - phase) * 9.0).clamp(0.0, 1.0);
    let bell = |x: f32| (-x * x).exp();
    for (row, line) in output
        .make_mut_slice()
        .chunks_exact_mut(width as usize)
        .enumerate()
    {
        let v = (row as f32 + 0.5) / height as f32;
        // The leading edge starts in the upper-left and curls downward as it travels.
        let spine = center - 0.20 * v + 0.05 * (v * 5.2 - phase * 4.0).sin();
        let half_width = (0.040 + 0.019 * bell((v - 0.48) / 0.37))
            * (1.0 - 0.32 * ((phase - 0.78) * 5.0).clamp(0.0, 1.0));
        let first = ((spine - half_width * 1.5) * width as f32).max(0.0) as usize;
        let last = ((spine + half_width * 1.5) * width as f32).ceil().max(0.0) as usize;
        for (col, out) in line.iter_mut().enumerate().take(last).skip(first) {
            let u = (col as f32 + 0.5) / width as f32;
            let q = (u - spine) / half_width;
            let glass = ((1.14 - q.abs()) * 3.2).clamp(0.0, 1.0);
            let dx = (-q * 0.036 + (v * 9.0 + phase * 13.0).sin() * 0.009) * glass;
            let dy = (0.028 * (q * 2.4 + v * 3.7).sin() - 0.012) * glass;
            let color = sample(&source, u + dx, v + dy);
            let front = (0.18 + 0.47 * bell((v - 0.22) / 0.40)) * bell((q - 0.87) / 0.085);
            let back = (0.08 + 0.24 * bell((v - 0.76) / 0.35)) * bell((q + 0.87) / 0.11);
            let light = front + back + 0.12 * bell((q - 0.47) / 0.31);
            let alpha = (glass * 0.83 + light * 0.88).min(1.0) * envelope;
            let channel = |value: f32| {
                let base = value * (1.0 - glass * 0.11);
                (base + (255.0 - base) * light).clamp(0.0, 255.0) as u8
            };
            *out = Rgba8Pixel::new(
                channel(color[0]),
                channel(color[1]),
                channel(color[2]),
                (alpha * 255.0) as u8,
            );
        }
    }
    Image::from_rgba8(output)
}

pub(crate) fn preview_blur(source: Image) -> Image {
    let Some(source) = source.to_rgba8_premultiplied() else {
        return Image::default();
    };
    let Some(pixels) = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
        source.width(),
        source.height(),
        source.as_bytes(),
    ) else {
        return Image::default();
    };
    let longest = source.width().max(source.height());
    if longest == 0 {
        return Image::default();
    }
    let size = (480.0 / longest as f32).min(1.0);
    let width = ((source.width() as f32 * size).round() as u32).max(1);
    let height = ((source.height() as f32 * size).round() as u32).max(1);
    let reduced = image::imageops::resize(
        &pixels,
        width,
        height,
        image::imageops::FilterType::Triangle,
    );
    let blur = image::imageops::blur(&reduced, width.max(height) as f32 / 96.0);
    Image::from_rgba8_premultiplied(Texture::clone_from_slice(blur.as_raw(), width, height))
}
