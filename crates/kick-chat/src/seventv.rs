use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;
use tracing::debug;

#[derive(Debug, Clone)]
pub struct EmoteInfo {
    pub key: String,
    pub name: String,
    pub url: String,
    pub animated: bool,
}

#[derive(Debug, Clone, Default)]
pub struct EmoteSet {
    by_name: HashMap<String, EmoteInfo>,
}

impl EmoteSet {
    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&EmoteInfo> {
        self.by_name.get(name)
    }

    /// Fetches 7TV global emotes and (if available) Kick channel emotes.
    pub async fn fetch_for_kick_user(kick_user_id: Option<u64>) -> Self {
        let Ok(http) = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
        else {
            return Self::default();
        };

        let mut set = Self::default();

        // 1. Global 7TV emotes
        if let Ok(resp) = http
            .get("https://7tv.io/v3/emote-sets/global")
            .send()
            .await
            && let Ok(parsed) = resp.json::<SevenTvEmoteSet>().await
        {
            set.extend_from_7tv(parsed.emotes.unwrap_or_default());
        }

        // 2. Channel 7TV emotes for Kick user
        if let Some(uid) = kick_user_id {
            let url = format!("https://7tv.io/v3/users/kick/{uid}");
            if let Ok(resp) = http.get(&url).send().await
                && let Ok(parsed) = resp.json::<SevenTvUserResponse>().await
                && let Some(es) = parsed.emote_set
            {
                set.extend_from_7tv(es.emotes.unwrap_or_default());
            }
        }

        debug!("Loaded {} 7TV emotes", set.len());
        set
    }

    fn extend_from_7tv(&mut self, emotes: Vec<SevenTvEmote>) {
        for emote in emotes {
            let Some(data) = emote.data else { continue };
            let animated = data.animated.unwrap_or(false);
            let Some(host) = data.host else { continue };
            let Some(base_url) = host.url else { continue };
            let files = host.files.unwrap_or_default();

            let picked = pick_best_file(&files, animated);
            let Some(file_name) = picked else { continue };

            let full_url = if base_url.starts_with("//") {
                format!("https:{base_url}/{file_name}")
            } else if base_url.starts_with("http") {
                format!("{base_url}/{file_name}")
            } else {
                format!("https://{base_url}/{file_name}")
            };

            let key = format!("7tv:{}", emote.id);
            let is_gif = file_name.ends_with(".gif");
            self.by_name.insert(
                emote.name.clone(),
                EmoteInfo {
                    key,
                    name: emote.name,
                    url: full_url,
                    animated: animated && is_gif,
                },
            );
        }
    }
}

/// Picks a lightweight raster file (1x.gif for animated emotes, 1x.png/1x.webp for static).
fn pick_best_file(files: &[SevenTvFile], animated: bool) -> Option<&str> {
    let preferred: &[&str] = if animated {
        &["1x.gif", "2x.gif", "1x.webp", "1x.png"]
    } else {
        &["1x.png", "2x.png", "1x.webp", "2x.webp"]
    };
    for target in preferred {
        if let Some(f) = files.iter().find(|f| f.name == *target) {
            return Some(f.name.as_str());
        }
    }
    files
        .iter()
        .find(|f| f.name.ends_with(".gif") || f.name.ends_with(".png") || f.name.ends_with(".webp"))
        .map(|f| f.name.as_str())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatSegment {
    Text(String),
    Emote {
        key: String,
        name: String,
        url: String,
        animated: bool,
    },
}

/// Splits a Kick chat message into plain text runs, native Kick emotes `[emote:ID:NAME]`, and 7TV emotes.
pub fn parse_message_segments(content: &str, emotes: &EmoteSet) -> Vec<ChatSegment> {
    let cleaned = sanitize_chat_text(content);
    let mut segments: Vec<ChatSegment> = Vec::new();
    let mut text_buf = String::new();

    for token in cleaned.split_whitespace() {
        // Native Kick emote format: [emote:37226:KEKW]
        if let Some(inner) = token.strip_prefix("[emote:").and_then(|s| s.strip_suffix(']'))
            && let Some((id, name)) = inner.split_once(':')
            && !id.is_empty()
        {
            flush_text(&mut segments, &mut text_buf);
            segments.push(ChatSegment::Emote {
                key: format!("kick:{id}"),
                name: name.to_string(),
                url: format!("https://files.kick.com/emotes/{id}/fullsize"),
                animated: false,
            });
            continue;
        }

        // 7TV emote match by exact token name
        if let Some(emote) = emotes.get(token) {
            flush_text(&mut segments, &mut text_buf);
            segments.push(ChatSegment::Emote {
                key: emote.key.clone(),
                name: emote.name.clone(),
                url: emote.url.clone(),
                animated: emote.animated,
            });
            continue;
        }

        if !text_buf.is_empty() {
            text_buf.push(' ');
        }
        text_buf.push_str(token);
    }

    flush_text(&mut segments, &mut text_buf);
    segments
}

/// Strips invisible 7TV/Kick spam-bypass characters (e.g. U+E0000 tag block, U+034F)
/// and normalizes Unicode Mathematical Alphanumeric fonts (used by BotRix) to legible ASCII.
pub fn sanitize_chat_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let cp = ch as u32;
        // Strip invisible tag/filler characters that render as tofu boxes
        if matches!(
            cp,
            0x034F
                | 0x061C
                | 0x115F
                | 0x1160
                | 0x17B4
                | 0x17B5
                | 0x200B..=0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x206F
                | 0x3164
                | 0xFEFF
                | 0xE0000..=0xE007F
        ) {
            continue;
        }

        if let Some(mapped) = normalize_math_alnum(cp) {
            out.push(mapped);
        } else {
            out.push(ch);
        }
    }
    out
}

fn normalize_math_alnum(cp: u32) -> Option<char> {
    // Uppercase A-Z across Bold, Italic, Bold Italic, Script, Fraktur, Sans-Serif, Monospace, etc.
    const UPPER_BASES: &[u32] = &[
        0x1D400, 0x1D434, 0x1D468, 0x1D49C, 0x1D4D0, 0x1D504, 0x1D538, 0x1D56C, 0x1D5A0, 0x1D5D4,
        0x1D608, 0x1D63C, 0x1D670,
    ];
    const LOWER_BASES: &[u32] = &[
        0x1D41A, 0x1D44E, 0x1D482, 0x1D4B6, 0x1D4EA, 0x1D51E, 0x1D552, 0x1D586, 0x1D5BA, 0x1D5EE,
        0x1D622, 0x1D656, 0x1D68A,
    ];
    const DIGIT_BASES: &[u32] = &[0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6];

    for &base in UPPER_BASES {
        if (base..base + 26).contains(&cp) {
            return char::from_u32(('A' as u32) + (cp - base));
        }
    }
    for &base in LOWER_BASES {
        if (base..base + 26).contains(&cp) {
            return char::from_u32(('a' as u32) + (cp - base));
        }
    }
    for &base in DIGIT_BASES {
        if (base..base + 10).contains(&cp) {
            return char::from_u32(('0' as u32) + (cp - base));
        }
    }
    None
}

fn flush_text(segments: &mut Vec<ChatSegment>, buf: &mut String) {
    if !buf.is_empty() {
        segments.push(ChatSegment::Text(std::mem::take(buf)));
    }
}

#[derive(Debug, Deserialize)]
struct SevenTvUserResponse {
    emote_set: Option<SevenTvEmoteSet>,
}

#[derive(Debug, Deserialize)]
struct SevenTvEmoteSet {
    emotes: Option<Vec<SevenTvEmote>>,
}

#[derive(Debug, Deserialize)]
struct SevenTvEmote {
    id: String,
    name: String,
    data: Option<SevenTvEmoteData>,
}

#[derive(Debug, Deserialize)]
struct SevenTvEmoteData {
    animated: Option<bool>,
    host: Option<SevenTvHost>,
}

#[derive(Debug, Deserialize)]
struct SevenTvHost {
    url: Option<String>,
    files: Option<Vec<SevenTvFile>>,
}

#[derive(Debug, Deserialize)]
struct SevenTvFile {
    name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kick_and_7tv_emotes() {
        let mut set = EmoteSet::default();
        set.by_name.insert(
            "xdd".into(),
            EmoteInfo {
                key: "7tv:abc".into(),
                name: "xdd".into(),
                url: "https://cdn.7tv.app/emote/abc/1x.webp".into(),
                animated: false,
            },
        );

        let segs = parse_message_segments("hola [emote:123:KEKW] que tal xdd jajaja", &set);
        assert_eq!(segs.len(), 5);
        assert_eq!(segs[0], ChatSegment::Text("hola".into()));
        assert!(matches!(segs[1], ChatSegment::Emote { ref key, .. } if key == "kick:123"));
        assert_eq!(segs[2], ChatSegment::Text("que tal".into()));
        assert!(matches!(segs[3], ChatSegment::Emote { ref key, .. } if key == "7tv:abc"));
        assert_eq!(segs[4], ChatSegment::Text("jajaja".into()));
    }

    #[test]
    fn sanitizes_invisible_chars_and_math_bold() {
        let input = "𝐔𝐍𝐄𝐓𝐄 \u{E0000} \u{034F} 𝟏𝟐𝟑";
        assert_eq!(sanitize_chat_text(input), "UNETE   123");
    }
}
