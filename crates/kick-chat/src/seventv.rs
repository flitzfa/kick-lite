use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;
use tracing::debug;

#[derive(Debug, Clone)]
pub struct EmoteInfo {
    pub key: String,
    pub name: String,
    pub insert_text: String,
    pub url: String,
    pub animated: bool,
    pub is_kick_native: bool,
}

#[derive(Debug, Clone, Default)]
pub struct EmoteSet {
    by_name: HashMap<String, EmoteInfo>,
    kick_native: Vec<EmoteInfo>,
}

impl EmoteSet {
    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn kick_len(&self) -> usize {
        self.kick_native.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&EmoteInfo> {
        self.by_name.get(name)
    }

    /// Returns a page of 7TV emotes filtered by query, plus total matching count.
    pub fn list_7tv_page(
        &self,
        query: &str,
        page: usize,
        page_size: usize,
    ) -> (Vec<EmoteInfo>, usize) {
        let q = query.trim().to_ascii_lowercase();
        let mut items: Vec<EmoteInfo> = self
            .by_name
            .values()
            .filter(|e| q.is_empty() || e.name.to_ascii_lowercase().contains(&q))
            .cloned()
            .collect();
        items.sort_by_key(|a| a.name.to_ascii_lowercase());
        let total = items.len();
        let start = page.saturating_mul(page_size).min(total);
        let end = (start + page_size).min(total);
        (items[start..end].to_vec(), total)
    }

    /// Returns a page of native Kick emotes filtered by query, plus total matching count.
    pub fn list_kick_page(
        &self,
        query: &str,
        page: usize,
        page_size: usize,
    ) -> (Vec<EmoteInfo>, usize) {
        let q = query.trim().to_ascii_lowercase();
        let items: Vec<EmoteInfo> = self
            .kick_native
            .iter()
            .filter(|e| q.is_empty() || e.name.to_ascii_lowercase().contains(&q))
            .cloned()
            .collect();
        let total = items.len();
        let start = page.saturating_mul(page_size).min(total);
        let end = (start + page_size).min(total);
        (items[start..end].to_vec(), total)
    }

    /// Returns ranked emote suggestions (7TV + Kick) matching `query` for Tab/arrow autocomplete.
    /// Ranking: exact match > prefix match > substring match, then shorter name, then alphabetical.
    pub fn suggest_emotes(&self, query: &str, limit: usize) -> Vec<EmoteInfo> {
        let q = query.trim().trim_start_matches(':').to_ascii_lowercase();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }

        let mut seen = std::collections::HashSet::new();
        let mut scored: Vec<(u8, usize, String, EmoteInfo)> = Vec::new();

        for emote in self.by_name.values().chain(self.kick_native.iter()) {
            let lower = emote.name.to_ascii_lowercase();
            let rank = if lower == q {
                0
            } else if lower.starts_with(&q) {
                1
            } else if lower.contains(&q) {
                2
            } else {
                continue;
            };
            if seen.insert(lower.clone()) {
                scored.push((rank, lower.len(), lower, emote.clone()));
            }
        }

        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
        scored.into_iter().take(limit).map(|(_, _, _, e)| e).collect()
    }

    /// Finds a native Kick emote by `:Name:` shortcode (case-insensitive).
    pub fn get_kick_shortcode(&self, token: &str) -> Option<&EmoteInfo> {
        let name = token.strip_prefix(':')?.strip_suffix(':')?;
        if name.is_empty() {
            return None;
        }
        self.kick_native
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
    }

    /// Expands clean `:EmoteName:` shortcodes into Kick's wire format `[emote:ID:EmoteName]`
    /// right before sending a message to Kick's official chat API (even with surrounding punctuation).
    pub fn expand_for_kick_send(&self, input: &str) -> String {
        let mut out = String::with_capacity(input.len() + 16);
        for (idx, token) in input.split_whitespace().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            if let Some(emote) = self.get_kick_shortcode(token)
                && let Some(id) = emote.key.strip_prefix("kick:")
            {
                out.push_str(&format!("[emote:{id}:{}]", emote.name));
            } else {
                let (pre, core, suf) = split_surrounding_punct(token);
                if !core.is_empty()
                    && let Some(emote) = self.get_kick_shortcode(core)
                    && let Some(id) = emote.key.strip_prefix("kick:")
                {
                    out.push_str(pre);
                    out.push_str(&format!("[emote:{id}:{}]", emote.name));
                    out.push_str(suf);
                } else {
                    out.push_str(token);
                }
            }
        }
        out
    }

    /// Fetches 7TV global + channel emotes and native Kick channel + global emotes in parallel.
    pub async fn fetch_for_channel(slug: &str, kick_user_id: Option<u64>) -> Self {
        let (mut set, kick_native) = tokio::join!(
            Self::fetch_for_kick_user(kick_user_id),
            fetch_kick_native_emotes(slug),
        );
        set.kick_native = kick_native;
        set
    }

    /// Fetches 7TV global emotes and (if available) Kick channel emotes in parallel with 1 retry.
    pub async fn fetch_for_kick_user(kick_user_id: Option<u64>) -> Self {
        let Ok(http) = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build()
        else {
            return Self::default();
        };

        let global_fut = fetch_7tv_json::<SevenTvEmoteSet>(&http, "https://7tv.io/v3/emote-sets/global");
        let channel_fut = async {
            if let Some(uid) = kick_user_id {
                let url = format!("https://7tv.io/v3/users/kick/{uid}");
                fetch_7tv_json::<SevenTvUserResponse>(&http, &url).await
            } else {
                None
            }
        };

        let (global_res, channel_res) = tokio::join!(global_fut, channel_fut);
        let mut set = Self::default();

        if let Some(parsed) = global_res {
            set.extend_from_7tv(parsed.emotes.unwrap_or_default());
        }
        if let Some(parsed) = channel_res
            && let Some(es) = parsed.emote_set
        {
            set.extend_from_7tv(es.emotes.unwrap_or_default());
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
            self.by_name.insert(
                emote.name.clone(),
                EmoteInfo {
                    key,
                    insert_text: emote.name.clone(),
                    name: emote.name,
                    url: full_url,
                    animated,
                    is_kick_native: false,
                },
            );
        }
    }
}

/// Picks a lightweight raster file — prefers `1x.webp` (cached on 7TV CDN edge, ~2.6x smaller
/// than GIF, full 32-bit alpha & animated WebP support), with `.gif` / `.png` fallbacks.
fn pick_best_file(files: &[SevenTvFile], animated: bool) -> Option<&str> {
    let preferred: &[&str] = if animated {
        &["1x.webp", "1x.gif", "2x.webp", "2x.gif", "1x.png"]
    } else {
        &["1x.webp", "1x.png", "2x.webp", "2x.png"]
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

/// Splits a Kick chat message into plain text runs, native Kick emotes `[emote:ID:NAME]`
/// (even when glued together without spaces), and 7TV emotes.
pub fn parse_message_segments(content: &str, emotes: &EmoteSet) -> Vec<ChatSegment> {
    let cleaned = sanitize_chat_text(content);
    let mut segments: Vec<ChatSegment> = Vec::new();
    let mut text_buf = String::new();
    let mut rest = cleaned.as_str();

    while !rest.is_empty() {
        if let Some(start) = rest.find("[emote:") {
            let before = &rest[..start];
            push_text_and_7tv(before, emotes, &mut segments, &mut text_buf);

            let after_prefix = &rest[start + "[emote:".len()..];
            if let Some(end) = after_prefix.find(']') {
                let inner = &after_prefix[..end];
                if let Some((id, name)) = inner.split_once(':')
                    && !id.is_empty()
                    && id.chars().all(|c| c.is_ascii_digit())
                {
                    flush_text(&mut segments, &mut text_buf);
                    segments.push(ChatSegment::Emote {
                        key: format!("kick:{id}"),
                        name: name.to_string(),
                        url: format!("https://files.kick.com/emotes/{id}/fullsize"),
                        animated: true,
                    });
                    rest = &after_prefix[end + 1..];
                    continue;
                }
            }
            // Malformed `[emote:` — treat `[emote:` as plain text and advance.
            push_text_and_7tv("[emote:", emotes, &mut segments, &mut text_buf);
            rest = after_prefix;
        } else {
            push_text_and_7tv(rest, emotes, &mut segments, &mut text_buf);
            break;
        }
    }

    flush_text(&mut segments, &mut text_buf);
    segments
}

fn push_text_and_7tv(
    chunk: &str,
    emotes: &EmoteSet,
    segments: &mut Vec<ChatSegment>,
    text_buf: &mut String,
) {
    for token in chunk.split_whitespace() {
        // 1. Exact token match first (preserves emotes whose names contain punctuation like `:)`)
        if let Some(emote) = emotes.get(token).or_else(|| emotes.get_kick_shortcode(token)) {
            flush_text(segments, text_buf);
            segments.push(ChatSegment::Emote {
                key: emote.key.clone(),
                name: emote.name.clone(),
                url: emote.url.clone(),
                animated: emote.animated,
            });
            continue;
        }

        // 2. Strip surrounding punctuation (e.g. `KEKW!`, `(xdd)`, `catJAM,`, `:KEKW:?`)
        let (pre, core, suf) = split_surrounding_punct(token);
        if (!pre.is_empty() || !suf.is_empty())
            && !core.is_empty()
            && let Some(emote) = emotes.get(core).or_else(|| emotes.get_kick_shortcode(core))
        {
            if !pre.is_empty() {
                if !text_buf.is_empty() {
                    text_buf.push(' ');
                }
                text_buf.push_str(pre);
            }
            flush_text(segments, text_buf);
            segments.push(ChatSegment::Emote {
                key: emote.key.clone(),
                name: emote.name.clone(),
                url: emote.url.clone(),
                animated: emote.animated,
            });
            if !suf.is_empty() {
                text_buf.push_str(suf);
            }
            continue;
        }

        if !text_buf.is_empty() {
            text_buf.push(' ');
        }
        text_buf.push_str(token);
    }
}

fn is_wrapper_punct(ch: char) -> bool {
    matches!(
        ch,
        '.' | ',' | '!' | '?' | ';' | '(' | ')' | '[' | ']' | '"' | '\'' | '¡' | '¿'
    )
}

fn split_surrounding_punct(token: &str) -> (&str, &str, &str) {
    let start = token
        .char_indices()
        .find(|(_, c)| !is_wrapper_punct(*c))
        .map(|(i, _)| i)
        .unwrap_or(token.len());
    let end = token
        .char_indices()
        .rev()
        .find(|(_, c)| !is_wrapper_punct(*c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(start);
    if end <= start {
        return (token, "", "");
    }
    (&token[..start], &token[start..end], &token[end..])
}

async fn fetch_7tv_json<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
) -> Option<T> {
    for attempt in 0..2 {
        if let Ok(resp) = http.get(url).send().await
            && resp.status().is_success()
            && let Ok(parsed) = resp.json::<T>().await
        {
            return Some(parsed);
        }
        if attempt == 0 {
            tokio::time::sleep(Duration::from_millis(450)).await;
        }
    }
    None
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

async fn fetch_kick_native_emotes(slug: &str) -> Vec<EmoteInfo> {
    if slug.is_empty() || slug == "direct" {
        return Vec::new();
    }
    let url = format!("https://kick.com/emotes/{slug}");
    let curl_bin = if cfg!(windows) { "curl.exe" } else { "curl" };
    let mut cmd = tokio::process::Command::new(curl_bin);
    cmd.args([
        "-sSL",
        "--max-time",
        "8",
        "-H",
        "Accept: application/json",
        "-A",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        &url,
    ]);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let Ok(output) = cmd.output().await else {
        return Vec::new();
    };
    if !output.status.success() || output.stdout.is_empty() {
        return Vec::new();
    }

    let Ok(groups) = serde_json::from_slice::<Vec<KickEmoteGroup>>(&output.stdout) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for group in groups {
        for e in group.emotes.unwrap_or_default() {
            out.push(EmoteInfo {
                key: format!("kick:{}", e.id),
                insert_text: format!(":{}:", e.name),
                name: e.name,
                url: format!("https://files.kick.com/emotes/{}/fullsize", e.id),
                animated: true,
                is_kick_native: true,
            });
        }
    }
    debug!("Loaded {} native Kick emotes for '{slug}'", out.len());
    out
}

#[derive(Debug, Deserialize)]
struct KickEmoteGroup {
    emotes: Option<Vec<KickNativeEmote>>,
}

#[derive(Debug, Deserialize)]
struct KickNativeEmote {
    id: u64,
    name: String,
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
                insert_text: "xdd".into(),
                url: "https://cdn.7tv.app/emote/abc/1x.webp".into(),
                animated: false,
                is_kick_native: false,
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

    #[test]
    fn suggests_emotes_ranked_by_exact_prefix_contains() {
        let mut set = EmoteSet::default();
        for name in ["SuperCat", "catJAM", "cat"] {
            set.by_name.insert(
                name.into(),
                EmoteInfo {
                    key: format!("7tv:{name}"),
                    name: name.into(),
                    insert_text: name.into(),
                    url: String::new(),
                    animated: false,
                    is_kick_native: false,
                },
            );
        }
        set.kick_native.push(EmoteInfo {
            key: "kick:1".into(),
            name: "catDance".into(),
            insert_text: ":catDance:".into(),
            url: String::new(),
            animated: false,
            is_kick_native: true,
        });

        let res = set.suggest_emotes(":cat", 5);
        let names: Vec<&str> = res.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["cat", "catJAM", "catDance", "SuperCat"]);
    }

    #[test]
    fn e1_detects_7tv_and_kick_emotes_with_surrounding_punctuation() {
        let mut set = EmoteSet::default();
        set.by_name.insert(
            "KEKW".into(),
            EmoteInfo {
                key: "7tv:k1".into(),
                name: "KEKW".into(),
                insert_text: "KEKW".into(),
                url: "https://cdn.7tv.app/emote/k1/1x.webp".into(),
                animated: false,
                is_kick_native: false,
            },
        );
        set.by_name.insert(
            ":)".into(),
            EmoteInfo {
                key: "7tv:smile".into(),
                name: ":)".into(),
                insert_text: ":)".into(),
                url: "https://cdn.7tv.app/emote/smile/1x.webp".into(),
                animated: false,
                is_kick_native: false,
            },
        );
        set.kick_native.push(EmoteInfo {
            key: "kick:42".into(),
            name: "catDance".into(),
            insert_text: ":catDance:".into(),
            url: "https://files.kick.com/emotes/42/fullsize".into(),
            animated: true,
            is_kick_native: true,
        });

        let segs = parse_message_segments("hola (KEKW)! :) :catDance:?", &set);
        let emote_names: Vec<&str> = segs
            .iter()
            .filter_map(|s| match s {
                ChatSegment::Emote { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(emote_names, vec!["KEKW", ":)", "catDance"]);

        // Contract E5: Kick shortcode expansion preserves surrounding punctuation
        assert_eq!(
            set.expand_for_kick_send("gg :catDance:!"),
            "gg [emote:42:catDance]!"
        );
    }
}
