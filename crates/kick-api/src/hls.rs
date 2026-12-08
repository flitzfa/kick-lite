use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamQuality {
    pub label: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub bandwidth: u64,
    pub url: String,
}

/// Parses an HLS master playlist (`#EXT-X-STREAM-INF`) into sorted qualities (highest first).
pub fn parse_master_playlist(master_url: &str, body: &str) -> Vec<StreamQuality> {
    let mut qualities = Vec::new();
    let mut lines = body.lines().peekable();

    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if !trimmed.starts_with("#EXT-X-STREAM-INF:") {
            continue;
        }

        let attrs = &trimmed["#EXT-X-STREAM-INF:".len()..];
        let bandwidth = extract_attr(attrs, "BANDWIDTH")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);

        let (width, height) = extract_attr(attrs, "RESOLUTION")
            .and_then(|res| {
                let (w, h) = res.split_once('x')?;
                Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?))
            })
            .map(|(w, h)| (Some(w), Some(h)))
            .unwrap_or((None, None));

        let fps = extract_attr(attrs, "FRAME-RATE")
            .and_then(|v| v.parse::<f64>().ok())
            .map(|f| f.round() as u32);

        let video_name = extract_attr(attrs, "VIDEO").map(|s| s.trim_matches('"').to_string());

        // Find the next non-empty, non-comment URI line.
        let uri = loop {
            match lines.next() {
                Some(next_line) => {
                    let candidate = next_line.trim();
                    if candidate.is_empty() || candidate.starts_with('#') {
                        continue;
                    }
                    break Some(candidate);
                }
                None => break None,
            }
        };

        let Some(uri) = uri else { continue };
        let resolved_url = resolve_uri(master_url, uri);

        let label = match (height, fps, video_name) {
            (Some(h), Some(f), _) if f >= 45 => format!("{h}p{f}"),
            (Some(h), _, _) => format!("{h}p"),
            (None, _, Some(name)) if !name.is_empty() => name,
            _ => format!("{}kbps", bandwidth / 1000),
        };

        qualities.push(StreamQuality {
            label,
            width,
            height,
            fps,
            bandwidth,
            url: resolved_url,
        });
    }

    qualities.sort_by(|a, b| {
        b.height
            .unwrap_or(0)
            .cmp(&a.height.unwrap_or(0))
            .then_with(|| b.fps.unwrap_or(0).cmp(&a.fps.unwrap_or(0)))
            .then_with(|| b.bandwidth.cmp(&a.bandwidth))
    });

    qualities
}

/// Selects a quality by selector string (`best`, `worst`, `1080p`, `720p60`, `480`, etc.).
pub fn select_quality<'a>(
    qualities: &'a [StreamQuality],
    selector: &str,
) -> Option<&'a StreamQuality> {
    if qualities.is_empty() {
        return None;
    }

    let sel = selector.trim().to_ascii_lowercase();
    if sel.is_empty() || sel == "best" || sel == "source" || sel == "auto" {
        return qualities.first();
    }
    if sel == "worst" || sel == "low" {
        return qualities.last();
    }

    // Exact label match first (e.g. "720p60" or "720p").
    if let Some(exact) = qualities
        .iter()
        .find(|q| q.label.to_ascii_lowercase() == sel)
    {
        return Some(exact);
    }

    // Match by target height (e.g. "720p" or "720").
    let target_height = sel.trim_end_matches('p').parse::<u32>().ok();
    if let Some(target) = target_height {
        if let Some(matched) = qualities.iter().find(|q| q.height == Some(target)) {
            return Some(matched);
        }
        // Fallback to closest height <= target, otherwise lowest available.
        return qualities
            .iter()
            .find(|q| q.height.is_some_and(|h| h <= target))
            .or_else(|| qualities.last());
    }

    // Substring fallback.
    qualities
        .iter()
        .find(|q| q.label.to_ascii_lowercase().contains(&sel))
        .or_else(|| qualities.first())
}

fn extract_attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while !rest.is_empty() {
        let eq_pos = rest.find('=')?;
        let current_key = rest[..eq_pos].trim();
        rest = &rest[eq_pos + 1..];

        let (value, next_rest) = if let Some(after_quote) = rest.strip_prefix('"') {
            let end_quote = after_quote.find('"')?;
            let val = &rest[..end_quote + 2];
            let rem = after_quote[end_quote + 1..]
                .trim_start()
                .trim_start_matches(',');
            (val, rem)
        } else if let Some(comma) = rest.find(',') {
            (&rest[..comma], &rest[comma + 1..])
        } else {
            (rest, "")
        };

        if current_key.eq_ignore_ascii_case(key) {
            return Some(value.trim());
        }
        rest = next_rest.trim_start();
    }
    None
}

fn resolve_uri(base_url: &str, uri: &str) -> String {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        return uri.to_string();
    }
    if let Some(stripped) = uri.strip_prefix('/') {
        // Root-relative URI
        if let Some(scheme_end) = base_url.find("://") {
            let after_scheme = &base_url[scheme_end + 3..];
            if let Some(host_end) = after_scheme.find('/') {
                let origin = &base_url[..scheme_end + 3 + host_end];
                return format!("{origin}/{stripped}");
            }
            return format!("{base_url}/{stripped}");
        }
    }
    // Path-relative URI
    let without_query = base_url.split('?').next().unwrap_or(base_url);
    match without_query.rfind('/') {
        Some(idx) => format!("{}/{}", &without_query[..idx], uri),
        None => uri.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_M3U8: &str = r#"#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=6200000,RESOLUTION=1920x1080,FRAME-RATE=60.000,VIDEO="1080p60"
https://cdn.example.com/live/1080p60/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3100000,RESOLUTION=1280x720,FRAME-RATE=60.000,VIDEO="720p60"
720p60/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=852x480,FRAME-RATE=30.000,VIDEO="480p30"
/live/480p30/index.m3u8
"#;

    #[test]
    fn parses_and_sorts_hls_qualities() {
        let qualities = parse_master_playlist("https://cdn.example.com/live/master.m3u8", SAMPLE_M3U8);
        assert_eq!(qualities.len(), 3);
        assert_eq!(qualities[0].label, "1080p60");
        assert_eq!(qualities[1].label, "720p60");
        assert_eq!(qualities[1].url, "https://cdn.example.com/live/720p60/index.m3u8");
        assert_eq!(qualities[2].label, "480p");
        assert_eq!(qualities[2].url, "https://cdn.example.com/live/480p30/index.m3u8");
    }

    #[test]
    fn selects_requested_quality() {
        let qualities = parse_master_playlist("https://cdn.example.com/live/master.m3u8", SAMPLE_M3U8);
        assert_eq!(select_quality(&qualities, "best").unwrap().label, "1080p60");
        assert_eq!(select_quality(&qualities, "720p").unwrap().label, "720p60");
        assert_eq!(select_quality(&qualities, "worst").unwrap().label, "480p");
    }
}
