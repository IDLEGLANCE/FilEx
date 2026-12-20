use image::RgbaImage;
use image_webp::{ColorType, EncoderParams, WebPEncoder};
use std::io::{self, Seek, Write};

/// Stores the frame bitstreams from the still WebP encoder in an animation container.
pub(crate) struct Encoder<W> {
    writer: W,
    frame_data: Vec<u8>,
}

impl<W: Write + Seek> Encoder<W> {
    pub(crate) fn new(
        mut writer: W,
        width: u32,
        height: u32,
        loops: u16,
        profile: Option<&[u8]>,
    ) -> io::Result<Self> {
        writer.write_all(b"RIFF\0\0\0\0WEBP")?;
        let mut canvas = [0; 10];
        canvas[0] = 0x12 | if profile.is_some() { 0x20 } else { 0 }; // Alpha, animation, optional ICC.
        canvas[4..7].copy_from_slice(&u24(width - 1));
        canvas[7..10].copy_from_slice(&u24(height - 1));
        chunk(&mut writer, b"VP8X", &[&canvas])?;
        if let Some(profile) = profile {
            chunk(&mut writer, b"ICCP", &[profile])?;
        }
        let mut animation = [0; 6];
        animation[4..].copy_from_slice(&loops.to_le_bytes());
        chunk(&mut writer, b"ANIM", &[&animation])?;
        Ok(Self {
            writer,
            frame_data: Vec::new(),
        })
    }

    pub(crate) fn frame(
        &mut self,
        pixels: &RgbaImage,
        x: u32,
        y: u32,
        duration_ms: u32,
        quality: u8,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.frame_data.clear();
        let mut params = EncoderParams::default();
        params.use_lossy = quality < 100 && pixels.width() < 16_384 && pixels.height() < 16_384;
        params.lossy_quality = quality;
        let mut encoder = WebPEncoder::new(&mut self.frame_data);
        encoder.set_params(params);
        encoder.encode(
            pixels.as_raw(),
            pixels.width(),
            pixels.height(),
            ColorType::Rgba8,
        )?;
        let mut frame = self
            .frame_data
            .get(12..)
            .ok_or("Could not encode the WebP frame.")?;
        if frame.starts_with(b"VP8X") {
            // The still-image wrapper adds a 10-byte extended header for lossy alpha.
            frame = frame
                .get(18..)
                .ok_or("Could not read the extended WebP header.")?;
        }
        if ![b"VP8L", b"VP8 ", b"ALPH"]
            .iter()
            .any(|tag| frame.starts_with(*tag))
        {
            return Err("Could not read the encoded WebP frame.".into());
        }
        let mut header = [0; 16];
        header[0..3].copy_from_slice(&u24(x / 2));
        header[3..6].copy_from_slice(&u24(y / 2));
        header[6..9].copy_from_slice(&u24(pixels.width() - 1));
        header[9..12].copy_from_slice(&u24(pixels.height() - 1));
        header[12..15].copy_from_slice(&u24(duration_ms.min(0x00ff_ffff)));
        header[15] = 0x02; // Replace this region, leaving the rest of the canvas intact.
        chunk(&mut self.writer, b"ANMF", &[&header, frame])?;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> io::Result<()> {
        let length = riff_size(self.writer.stream_position()? - 8)?;
        self.writer.seek(io::SeekFrom::Start(4))?;
        self.writer.write_all(&length.to_le_bytes())?;
        self.writer.flush()
    }
}

fn u24(value: u32) -> [u8; 3] {
    let [a, b, c, _] = value.to_le_bytes();
    [a, b, c]
}

fn riff_size(length: u64) -> io::Result<u32> {
    u32::try_from(length).map_err(|_| io::Error::other("The WebP animation exceeds 4 GB."))
}

fn chunk(writer: &mut impl Write, tag: &[u8; 4], parts: &[&[u8]]) -> io::Result<()> {
    let length = riff_size(parts.iter().map(|part| part.len() as u64).sum())?;
    writer.write_all(tag)?;
    writer.write_all(&length.to_le_bytes())?;
    for part in parts {
        writer.write_all(part)?;
    }
    if length % 2 != 0 {
        writer.write_all(&[0])?;
    }
    Ok(())
}
