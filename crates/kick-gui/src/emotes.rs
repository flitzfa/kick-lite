use std::io::Cursor;

use iced::widget::image::Handle;
use image::AnimationDecoder;
use image::codecs::gif::GifDecoder;
use image_webp::WebPDecoder;

const MAX_ANIM_FRAMES: usize = 36;

#[derive(Debug, Clone)]
pub enum CachedEmote {
    Static(Handle),
    Animated {
        frames: Vec<(Handle, u32)>,
        total_ms: u32,
    },
}

impl CachedEmote {
    pub fn is_animated(&self) -> bool {
        matches!(self, Self::Animated { .. })
    }

    pub fn handle_at(&self, elapsed_ms: u64) -> Handle {
        match self {
            Self::Static(h) => h.clone(),
            Self::Animated { frames, total_ms } => {
                if frames.is_empty() || *total_ms == 0 {
                    return frames
                        .first()
                        .map(|(h, _)| h.clone())
                        .unwrap_or_else(|| Handle::from_bytes(Vec::new()));
                }
                let mut t = (elapsed_ms % (*total_ms as u64)) as u32;
                for (handle, delay) in frames {
                    if t < *delay {
                        return handle.clone();
                    }
                    t = t.saturating_sub(*delay);
                }
                frames[0].0.clone()
            }
        }
    }
}

/// Decodes emote bytes into either a lightweight static handle or a frame-capped animated emote.
/// Auto-detects both GIF87a/GIF89a and animated WebP so all 7TV and native Kick animated emotes play.
pub fn decode_emote(bytes: Vec<u8>, animated_hint: bool) -> Option<CachedEmote> {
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

    Some(CachedEmote::Static(Handle::from_bytes(bytes)))
}

fn decode_webp_frames(bytes: &[u8]) -> Option<CachedEmote> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
    if !decoder.is_animated() {
        return None;
    }

    let (w, h) = decoder.dimensions();
    let num_frames = decoder.num_frames() as usize;
    if num_frames <= 1 || w == 0 || h == 0 || w > 512 || h > 512 {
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

        let delay_ms = (raw_delay.max(20) * step as u32).clamp(30, 1000);
        let rgba = if has_alpha {
            frame_buf.clone()
        } else {
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for chunk in frame_buf.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        };

        let handle = Handle::from_rgba(w, h, rgba);
        total_ms = total_ms.saturating_add(delay_ms);
        frames.push((handle, delay_ms));
        if frames.len() >= MAX_ANIM_FRAMES {
            break;
        }
    }

    if frames.len() <= 1 {
        return None;
    }

    Some(CachedEmote::Animated { frames, total_ms })
}

fn decode_gif_frames(bytes: &[u8]) -> Option<CachedEmote> {
    let decoder = GifDecoder::new(Cursor::new(bytes)).ok()?;
    let raw_frames: Vec<_> = decoder.into_frames().flatten().collect();
    if raw_frames.len() <= 1 {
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
        let raw_delay = if den == 0 { 80 } else { num / den };
        let delay_ms = (raw_delay.max(20) * step as u32).clamp(30, 1000);
        let rgba = frame.into_buffer();
        let (w, h) = rgba.dimensions();
        let handle = Handle::from_rgba(w, h, rgba.into_raw());
        total_ms = total_ms.saturating_add(delay_ms);
        frames.push((handle, delay_ms));
        if frames.len() >= MAX_ANIM_FRAMES {
            break;
        }
    }

    if frames.len() <= 1 {
        return None;
    }

    Some(CachedEmote::Animated { frames, total_ms })
}
