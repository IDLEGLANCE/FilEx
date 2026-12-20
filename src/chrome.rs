use crate::{
    AppWindow, GlassScene,
    glass::{lens, soften},
};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

type Texture = SharedPixelBuffer<Rgba8Pixel>;

const SILVER: f32 = 208.0; // #d0d0d0
const SPEED: f32 = 0.15;
const AMPLITUDE: f32 = 0.2;
const DETAIL: u8 = 3;
const THICKNESS: f32 = 1.3;
const FREQUENCY_X: f32 = 1.9;
const FREQUENCY_Y: f32 = 2.5;
const DEPTH: f32 = 0.8;
const ROUGHNESS: f32 = 0.4;
const EXPOSURE: f32 = 1.0;
const TILT: f32 = 1.0;
const INTRO_SECONDS: f32 = 1.8;

struct Request {
    width: f32,
    height: f32,
    animated: bool,
    time: Instant,
}

pub fn connect(ui: &AppWindow) {
    let (sender, receiver) = mpsc::channel::<Request>();
    let textures = Arc::new(Mutex::new(None::<(Texture, Texture)>));
    let sampler_textures = Arc::clone(&textures);
    ui.global::<GlassScene>()
        .on_sample_chrome(move |region, width, height, _revision| {
            let frame = sampler_textures
                .lock()
                .expect("chrome texture cache lock poisoned");
            frame.as_ref().map_or_else(Image::default, |(sharp, soft)| {
                lens(sharp, soft, region, width, height, 12_500.0)
            })
        });
    let weak = ui.as_weak();
    let worker = std::thread::Builder::new()
        .name("liquid-chrome".into())
        .spawn(move || {
            let mut last_time = None;
            let mut time = 0.95;
            let mut intro = 0.0_f32;
            while let Ok(first) = receiver.recv() {
                // Render the most recent request after a resize or a slow frame.
                let request = receiver.try_iter().last().unwrap_or(first);
                if request.animated {
                    let elapsed = last_time.replace(request.time).map_or(0.042, |last| {
                        request.time.duration_since(last).as_secs_f32().min(0.085)
                    });
                    time += SPEED * elapsed;
                    intro = (intro + elapsed / INTRO_SECONDS).min(1.0);
                } else {
                    last_time = None;
                    intro = 1.0;
                }

                let resolution = (request.width / 480.0).max(request.height / 330.0).max(1.0);
                let width = ((request.width / resolution).round() as u32).max(2);
                let height = ((request.height / resolution).round() as u32).max(2);
                let surface = render(width, height, time, 1.0 - (1.0 - intro).powi(3));
                let softened = soften(&surface);
                let textures = Arc::clone(&textures);
                if weak
                    .upgrade_in_event_loop(move |ui| {
                        let scene = ui.global::<GlassScene>();
                        *textures.lock().expect("chrome texture cache lock poisoned") =
                            Some((surface.clone(), softened));
                        scene.set_chrome_image(Image::from_rgba8(surface));
                        scene.set_chrome_revision(scene.get_chrome_revision().wrapping_add(1));
                        scene.set_chrome_ready(true);
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
    if worker.is_err() {
        return;
    }
    ui.global::<GlassScene>()
        .on_render_chrome(move |width, height, animated| {
            let _ = sender.send(Request {
                width,
                height,
                animated,
                time: Instant::now(),
            });
        });
    ui.invoke_refresh_chrome();
}

fn relief(mut x: f32, mut y: f32, time: f32, presence: f32, sharpness: f32) -> f32 {
    for level in 1..=DETAIL {
        let frequency = f32::from(level);
        let fold = AMPLITUDE * presence / frequency;
        x += fold * (y * FREQUENCY_X * frequency + time).cos();
        y += fold * (x * FREQUENCY_Y * frequency + time).cos();
    }
    let ridge = (sharpness * (time - x - y).sin()).tanh();
    ridge * (DEPTH * presence * 0.58)
}

fn softbox(x: f32, y: f32, center_x: f32, center_y: f32, width: f32, height: f32) -> f32 {
    let x = (x - center_x) / (width + ROUGHNESS * 0.29);
    let y = (y - center_y) / (height + ROUGHNESS * 0.29);
    (-(x * x + y * y) * 1.65).exp()
}

fn reflection(slope_x: f32, slope_y: f32, yaw: f32, pitch: f32) -> f32 {
    let slope = slope_x * slope_x + slope_y * slope_y;
    let projection = (1.0 + slope * 0.095).sqrt().recip();
    let x = -slope_x * projection + yaw;
    let y = -slope_y * projection + pitch;
    let radius = (x * x + y * y).sqrt();

    let key = softbox(x, y, -0.38, 0.47, 0.49, 0.13);
    let strip = softbox(x, y, 0.53, 0.14, 0.10, 0.39);
    let base = softbox(x, y, -0.20, -0.60, 0.51, 0.10);
    let rim_position = (radius - 0.97) / (0.075 + ROUGHNESS * 0.16);
    let rim = (-rim_position * rim_position).exp();
    let edge_light = (1.0 + y * 0.6 - x * 0.17).clamp(0.18, 1.8);
    let rim_dark = (1.0 - ((radius - 1.14) / 0.18).abs()).max(0.0);
    let far = ((radius - 1.30) / 0.57).clamp(0.0, 1.0);
    let studio = 0.008 + key * 1.75 + strip * 1.20 + base * 0.83 + rim * edge_light * 0.40;
    let light = (studio * (1.0 - 0.84 * rim_dark) + far * 0.44 * edge_light) * EXPOSURE;
    (light / (light + 0.66)).sqrt() * SILVER
}

fn render(width: u32, height: u32, time: f32, presence: f32) -> SharedPixelBuffer<Rgba8Pixel> {
    let scale = 2.0 / width.min(height) as f32;
    let half_width = width as f32 / 2.0;
    let half_height = height as f32 / 2.0;
    let sharpness = 5.0 / (3.0 * THICKNESS);
    let pitch = width as usize + 2;
    let mut field = Vec::with_capacity(pitch * (height as usize + 2));
    for row in 0..height + 2 {
        for col in 0..width + 2 {
            let x = (col as f32 - 0.5 - half_width) * scale;
            let y = (half_height + 0.5 - row as f32) * scale;
            field.push(relief(x, y, time, presence, sharpness));
        }
    }

    let yaw = (time * 1.3).sin() * TILT * 0.20 * presence;
    let pitch_offset = (time * 0.9 + 1.7).sin() * TILT * 0.14 * presence;
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    for (row, line) in buffer
        .make_mut_slice()
        .chunks_exact_mut(width as usize)
        .enumerate()
    {
        let row_start = (row + 1) * pitch + 1;
        for (col, out) in line.iter_mut().enumerate() {
            let index = row_start + col;
            let slope_x = (field[index + 1] - field[index - 1]) / (2.0 * scale);
            let slope_y = (field[index - pitch] - field[index + pitch]) / (2.0 * scale);
            let light = reflection(slope_x, slope_y, yaw, pitch_offset);
            let intensity = 12.0 + light * 0.83 * (0.33 + 0.67 * presence);
            let gray = intensity.clamp(0.0, 255.0) as u8;
            *out = Rgba8Pixel::new(gray, gray, gray, 255);
        }
    }
    buffer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_is_silver_and_changes_with_time() {
        let first = render(160, 112, 0.95, 1.0);
        let next = render(160, 112, 1.41, 1.0);
        assert_ne!(first.as_slice(), next.as_slice());
        assert!(
            first
                .as_slice()
                .iter()
                .all(|pixel| pixel.r == pixel.g && pixel.g == pixel.b && pixel.a == 255)
        );
        assert!(first.as_slice().iter().any(|pixel| pixel.r > 135));
    }
}
