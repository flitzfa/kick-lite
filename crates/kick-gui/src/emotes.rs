use std::io::Cursor;

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions, Vec2};
use image::AnimationDecoder;
use image::codecs::gif::GifDecoder;
use image_webp::WebPDecoder;

const MAX_ANIM_FRAMES: usize = 36;
const MAX_EMOTE_DIM: u32 = 1024;

/// Decoded emote frames ready to be uploaded to OpenGL textures on the UI thread.
pub enum DecodedEmote {
    Static(ColorImage),
    Animated {
        frames: Vec<(ColorImage, u32)>,
        total_ms: u32,
    },
}

/// GPU-backed emote texture(s) cached in OpenGL memory.
pub enum UploadedEmote {
    Static(TextureHandle),
    Animated {
        frames: Vec<(TextureHandle, u32)>,
        total_ms: u32,
    },
}

impl UploadedEmote {
    pub fn upload(ctx: &egui::Context, key: &str, decoded: DecodedEmote) -> Self {
        match decoded {
            DecodedEmote::Static(img) => {
                let tex = ctx.load_texture(format!("em_{key}"), img, TextureOptions::LINEAR);
                Self::Static(tex)
            }
            DecodedEmote::Animated { frames, total_ms } => {
                let uploaded: Vec<(TextureHandle, u32)> = frames
                    .into_iter()
                    .enumerate()
                    .map(|(i, (img, delay))| {
                        let tex = ctx.load_texture(
                            format!("em_{key}_{i}"),
                            img,
                            TextureOptions::LINEAR,
                        );
                        (tex, delay)
                    })
                    .collect();
                Self::Animated {
                    frames: uploaded,
                    total_ms,
                }
            }
        }
    }

    pub fn is_animated(&self) -> bool {
        matches!(self, Self::Animated { .. })
    }

    pub fn texture_at(&self, elapsed_ms: u64) -> &TextureHandle {
        match self {
            Self::Static(tex) => tex,
            Self::Animated { frames, total_ms } => {
                if frames.is_empty() || *total_ms == 0 {
                    return &frames[0].0;
                }
                let mut t = (elapsed_ms % (*total_ms as u64)) as u32;
                for (tex, delay) in frames {
                    if t < *delay {
                        return tex;
                    }
                    t = t.saturating_sub(*delay);
                }
                &frames[0].0
            }
        }
    }

    pub fn size_for_height(&self, target_h: f32) -> Vec2 {
        let tex = match self {
            Self::Static(t) => t,
            Self::Animated { frames, .. } => &frames[0].0,
        };
        let sz = tex.size_vec2();
        if sz.y <= 0.0 {
            return Vec2::splat(target_h);
        }
        let aspect = (sz.x / sz.y).clamp(0.4, 4.0);
        Vec2::new(target_h * aspect, target_h)
    }
}

/// Decodes emote bytes (GIF87a/89a, animated WebP, static WebP/PNG/JPEG) on a background thread.
pub fn decode_emote(bytes: Vec<u8>, animated_hint: bool) -> Option<DecodedEmote> {
    if bytes.is_empty() {
        return None;
    }

    let is_gif = bytes.starts_with(b"GIF8");
    let is_webp = bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";

    if is_webp && let Some(anim) = decode_webp_frames(&bytes) {
        return Some(anim);
    }

    if (animated_hint || is_gif)
        && let Some(anim) = decode_gif_frames(&bytes)
    {
        return Some(anim);
    }

    // Static fallback (WebP via image-webp or PNG/JPEG/GIF via `image` crate)
    if is_webp && let Some(img) = decode_static_webp(&bytes) {
        return Some(DecodedEmote::Static(img));
    }

    let dyn_img = image::load_from_memory(&bytes).ok()?;
    let rgba = dyn_img.into_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    Some(DecodedEmote::Static(ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        rgba.as_raw(),
    )))
}

fn decode_static_webp(bytes: &[u8]) -> Option<ColorImage> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || w > MAX_EMOTE_DIM || h > MAX_EMOTE_DIM {
        return None;
    }
    let has_alpha = decoder.has_alpha();
    let bpp = if has_alpha { 4 } else { 3 };
    let mut buf = vec![0u8; (w as usize) * (h as usize) * bpp];
    decoder.read_image(&mut buf).ok()?;
    let rgba = if has_alpha {
        buf
    } else {
        let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for c in buf.as_chunks::<3>().0 {
            out.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
        out
    };
    Some(ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        &rgba,
    ))
}

fn decode_webp_frames(bytes: &[u8]) -> Option<DecodedEmote> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
    if !decoder.is_animated() {
        return None;
    }

    let (w, h) = decoder.dimensions();
    let num_frames = decoder.num_frames() as usize;
    if num_frames <= 1 || w == 0 || h == 0 || w > MAX_EMOTE_DIM || h > MAX_EMOTE_DIM {
        return None;
    }

    let has_alpha = decoder.has_alpha();
    let bpp = if has_alpha { 4 } else { 3 };
    let buf_len = (w as usize) * (h as usize) * bpp;
    let step = (num_frames / MAX_ANIM_FRAMES).max(1);

    let mut frame_buf = vec![0u8; buf_len];
    let mut frames = Vec::with_capacity(num_frames.min(MAX_ANIM_FRAMES));
    let mut total_ms: u32 = 0;

    for idx in 0..num_frames {
        let raw_delay = match decoder.read_frame(&mut frame_buf) {
            Ok(d) => d,
            Err(_) => break,
        };
        if idx % step != 0 {
            continue;
        }

        let delay_ms = raw_delay.max(20).saturating_mul(step as u32).clamp(30, 1000);
        let rgba = if has_alpha {
            frame_buf.clone()
        } else {
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for chunk in frame_buf.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        };

        let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
        total_ms = total_ms.saturating_add(delay_ms);
        frames.push((img, delay_ms));
        if frames.len() >= MAX_ANIM_FRAMES {
            break;
        }
    }

    if frames.len() <= 1 {
        return None;
    }

    Some(DecodedEmote::Animated { frames, total_ms })
}

fn decode_gif_frames(bytes: &[u8]) -> Option<DecodedEmote> {
    let decoder = GifDecoder::new(Cursor::new(bytes)).ok()?;
    let raw_frames: Vec<_> = decoder.into_frames().take(240).flatten().collect();
    if raw_frames.len() <= 1 {
        return None;
    }
    let (fw, fh) = raw_frames[0].buffer().dimensions();
    if fw == 0 || fh == 0 || fw > MAX_EMOTE_DIM || fh > MAX_EMOTE_DIM {
        return None;
    }

    let step = (raw_frames.len() / MAX_ANIM_FRAMES).max(1);
    let mut frames = Vec::with_capacity(raw_frames.len().min(MAX_ANIM_FRAMES));
    let mut total_ms: u32 = 0;

    for (idx, frame) in raw_frames.into_iter().enumerate() {
        if idx % step != 0 {
            continue;
        }
        let (num, den) = frame.delay().numer_denom_ms();
        let raw_delay = num.checked_div(den).unwrap_or(80);
        let delay_ms = raw_delay.max(20).saturating_mul(step as u32).clamp(30, 1000);
        let rgba = frame.into_buffer();
        let (w, h) = rgba.dimensions();
        let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
        total_ms = total_ms.saturating_add(delay_ms);
        frames.push((img, delay_ms));
        if frames.len() >= MAX_ANIM_FRAMES {
            break;
        }
    }

    if frames.len() <= 1 {
        return None;
    }

    Some(DecodedEmote::Animated { frames, total_ms })
}
