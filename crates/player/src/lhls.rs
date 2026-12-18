use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Local HTTP loopback proxy that consumes Amazon IVS / Kick `#EXT-X-PREFETCH` LHLS segments
/// using live HTTP chunked streaming (`Transfer-Encoding: chunked`) and forwards raw MPEG-TS
/// bytes immediately to `mpv` with minimal latency (~2-3s glass-to-glass).
pub struct LhlsProxy {
    addr: SocketAddr,
    target_tx: watch::Sender<Option<String>>,
    generation: AtomicU64,
    server_task: JoinHandle<()>,
}

impl LhlsProxy {
    pub async fn start(initial_variant_url: String) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (target_tx, target_rx) = watch::channel(Some(initial_variant_url));

        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .tcp_nodelay(true)
            .pool_max_idle_per_host(4)
            .connect_timeout(Duration::from_secs(6))
            .build()
            .map_err(std::io::Error::other)?;

        let server_task = tokio::spawn(async move {
            let mut active_conn: Option<AbortOnDrop> = None;
            loop {
                let (socket, _) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(err) => {
                        warn!("LHLS proxy accept error: {err}");
                        break;
                    }
                };

                let _ = socket.set_nodelay(true);
                let url = target_rx.borrow().clone();
                let Some(variant_url) = url else {
                    break;
                };

                // Cancel any previous streaming connection so only the latest mpv loadfile runs.
                drop(active_conn.take());

                let http_clone = http.clone();
                active_conn = Some(AbortOnDrop(tokio::spawn(async move {
                    handle_client(socket, http_clone, variant_url).await;
                })));
            }
            drop(active_conn);
        });

        Ok(Self {
            addr,
            target_tx,
            generation: AtomicU64::new(1),
            server_task,
        })
    }

    /// Returns the local HTTP URL that `mpv` should open.
    pub fn stream_url(&self) -> String {
        let seq = self.generation.load(Ordering::Relaxed);
        format!("http://{}/live.ts?s={seq}", self.addr)
    }

    /// Switches to a new variant playlist URL (e.g., quality switch or live resync) and returns
    /// a fresh local URL so `mpv` opens a new streaming connection at the bleeding live edge.
    pub fn set_target_url(&self, variant_url: String) -> String {
        let _ = self.target_tx.send(Some(variant_url));
        let seq = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        format!("http://{}/live.ts?s={seq}", self.addr)
    }

    /// Triggers a live-edge reconnect on the current target URL (useful after pause/resync).
    pub fn next_live_url(&self) -> String {
        let seq = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        format!("http://{}/live.ts?s={seq}", self.addr)
    }

    pub fn stop(&self) {
        let _ = self.target_tx.send(None);
        self.server_task.abort();
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Drop for LhlsProxy {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn handle_client(mut socket: TcpStream, http: reqwest::Client, initial_url: String) {
    // Read minimal HTTP request headers from mpv.
    let mut req_buf = [0u8; 2048];
    let n = match tokio::time::timeout(Duration::from_secs(3), socket.read(&mut req_buf)).await {
        Ok(Ok(n)) if n > 0 => n,
        _ => return,
    };
    let req_head = String::from_utf8_lossy(&req_buf[..n]);
    let is_head = req_head.starts_with("HEAD ");

    let resp_headers = "HTTP/1.1 200 OK\r\n\
        Content-Type: video/mp2t\r\n\
        Cache-Control: no-store\r\n\
        Connection: close\r\n\r\n";
    if socket.write_all(resp_headers.as_bytes()).await.is_err() {
        return;
    }
    if is_head {
        let _ = socket.shutdown().await;
        return;
    }

    // Channel between playlist poller and live MPEG-TS chunk streamer.
    let (seg_tx, mut seg_rx) = mpsc::channel::<String>(8);

    let poller_http = http.clone();
    let _poller = AbortOnDrop(tokio::spawn(async move {
        poll_playlist_loop(poller_http, initial_url, seg_tx).await;
    }));

    while let Some(seg_url) = seg_rx.recv().await {
        // Keep queue fresh: if multiple segments backed up while stalled, skip to latest 2.
        let mut current = seg_url;
        let mut pending = VecDeque::new();
        while let Ok(newer) = seg_rx.try_recv() {
            pending.push_back(newer);
        }
        if pending.len() >= 2 {
            // Drain stale older segments and jump right to the bleeding edge.
            while pending.len() > 1 {
                let _ = pending.pop_front();
            }
            if let Some(latest) = pending.pop_front() {
                debug!("LHLS skipping stale queued segment(s) to stay on live edge");
                current = latest;
            }
        }

        if !stream_segment(&http, &current, &mut socket).await {
            break;
        }

        for next_url in pending {
            if !stream_segment(&http, &next_url, &mut socket).await {
                return;
            }
        }
    }
}

/// Streams a single MPEG-TS segment chunk-by-chunk as bytes arrive from CloudFront / CDN.
/// Returns `false` if the local mpv socket closed (meaning we should stop streaming).
async fn stream_segment(http: &reqwest::Client, url: &str, socket: &mut TcpStream) -> bool {
    let resp = match tokio::time::timeout(Duration::from_secs(8), http.get(url).send()).await {
        Ok(Ok(r)) if r.status().is_success() => r,
        Ok(Ok(r)) => {
            debug!("LHLS segment HTTP {} for {}", r.status(), segment_identity(url));
            return true;
        }
        Ok(Err(err)) => {
            debug!("LHLS segment request error: {err}");
            return true;
        }
        Err(_) => {
            debug!("LHLS segment connect timeout");
            return true;
        }
    };

    let mut resp = resp;
    loop {
        match tokio::time::timeout(Duration::from_secs(8), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                if chunk.is_empty() {
                    continue;
                }
                if socket.write_all(&chunk).await.is_err() {
                    // mpv closed the connection (quality switch, live resync, or stop).
                    return false;
                }
            }
            Ok(Ok(None)) => break, // Clean end of segment
            Ok(Err(err)) => {
                debug!("LHLS chunk read error: {err}");
                break;
            }
            Err(_) => {
                debug!("LHLS chunk read timeout");
                break;
            }
        }
    }
    true
}

/// Polls the HLS variant playlist continuously, preferring `#EXT-X-PREFETCH` URLs (Amazon IVS /
/// Kick LHLS) and gracefully falling back to `#EXTINF` segments if no prefetch tags exist.
async fn poll_playlist_loop(
    http: reqwest::Client,
    mut variant_url: String,
    seg_tx: mpsc::Sender<String>,
) {
    let mut seen_order: VecDeque<String> = VecDeque::with_capacity(64);
    let mut seen_set: HashSet<String> = HashSet::with_capacity(64);
    let mut first_poll = true;
    let mut error_backoff_ms: u64 = 500;

    loop {
        if seg_tx.is_closed() {
            break;
        }

        let body = match tokio::time::timeout(
            Duration::from_secs(6),
            http.get(&variant_url).send(),
        )
        .await
        {
            Ok(Ok(resp)) if resp.status().is_success() => {
                match tokio::time::timeout(Duration::from_secs(6), resp.text()).await {
                    Ok(Ok(txt)) => {
                        error_backoff_ms = 500;
                        txt
                    }
                    Ok(Err(err)) => {
                        debug!("LHLS playlist body error: {err}");
                        tokio::time::sleep(Duration::from_millis(error_backoff_ms)).await;
                        error_backoff_ms = (error_backoff_ms * 2).min(2500);
                        continue;
                    }
                    Err(_) => {
                        debug!("LHLS playlist body timed out");
                        tokio::time::sleep(Duration::from_millis(error_backoff_ms)).await;
                        error_backoff_ms = (error_backoff_ms * 2).min(2500);
                        continue;
                    }
                }
            }
            Ok(Ok(resp)) => {
                debug!("LHLS playlist HTTP {}", resp.status());
                tokio::time::sleep(Duration::from_millis(error_backoff_ms)).await;
                error_backoff_ms = (error_backoff_ms * 2).min(2500);
                continue;
            }
            Ok(Err(err)) => {
                debug!("LHLS playlist fetch error: {err}");
                tokio::time::sleep(Duration::from_millis(error_backoff_ms)).await;
                error_backoff_ms = (error_backoff_ms * 2).min(2500);
                continue;
            }
            Err(_) => {
                debug!("LHLS playlist fetch timeout");
                tokio::time::sleep(Duration::from_millis(error_backoff_ms)).await;
                error_backoff_ms = (error_backoff_ms * 2).min(2500);
                continue;
            }
        };

        // If caller passed a master playlist, resolve to the first variant automatically.
        if let Some(sub_variant) = extract_first_variant_if_master(&body, &variant_url) {
            variant_url = sub_variant;
            continue;
        }

        let parsed = parse_live_playlist(&body, &variant_url);
        let poll_ms = parsed.recommended_poll_ms();

        let candidates: Vec<String> = if !parsed.prefetch_urls.is_empty() {
            // Amazon IVS / Kick LHLS mode: consume #EXT-X-PREFETCH directly!
            // On first poll, mark all historical #EXTINF segments as seen so we never go backwards,
            // and start immediately on PREFETCH[0] (+ PREFETCH[1] queued right behind).
            if first_poll {
                for u in &parsed.media_urls {
                    remember_seen(&mut seen_order, &mut seen_set, segment_identity(u));
                }
            }
            parsed.prefetch_urls
        } else if !parsed.media_urls.is_empty() {
            // Standard HLS fallback: on first poll start on the newest single #EXTINF segment.
            if first_poll {
                let last_idx = parsed.media_urls.len().saturating_sub(1);
                for u in &parsed.media_urls[..last_idx] {
                    remember_seen(&mut seen_order, &mut seen_set, segment_identity(u));
                }
                vec![parsed.media_urls[last_idx].clone()]
            } else {
                parsed.media_urls
            }
        } else {
            Vec::new()
        };

        if !candidates.is_empty() {
            first_poll = false;
        }

        for url in candidates {
            let id = segment_identity(&url);
            if seen_set.contains(&id) {
                continue;
            }
            remember_seen(&mut seen_order, &mut seen_set, id);
            if seg_tx.send(url).await.is_err() {
                return;
            }
        }

        // Poll at ~1.0s (half a typical 2s chunk, ~1/4 of a 4s segment) so new PREFETCH URLs
        // are queued long before the currently streaming segment reaches EOF.
        tokio::time::sleep(Duration::from_millis(poll_ms)).await;
    }
}

fn remember_seen(order: &mut VecDeque<String>, set: &mut HashSet<String>, id: String) {
    if set.insert(id.clone()) {
        order.push_back(id);
        while order.len() > 64 {
            if let Some(old) = order.pop_front() {
                set.remove(&old);
            }
        }
    }
}

#[derive(Debug, Default)]
struct ParsedLivePlaylist {
    media_urls: Vec<String>,
    prefetch_urls: Vec<String>,
    target_duration_secs: Option<f64>,
}

impl ParsedLivePlaylist {
    fn recommended_poll_ms(&self) -> u64 {
        let dur = self.target_duration_secs.unwrap_or(4.0);
        // Poll ~every 1.0s-1.5s for 4-6s target durations, faster for 2s segments.
        ((dur * 250.0) as u64).clamp(700, 1500)
    }
}

fn parse_live_playlist(body: &str, base_url: &str) -> ParsedLivePlaylist {
    let mut out = ParsedLivePlaylist::default();
    let mut expect_media_uri = false;

    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            if let Ok(v) = rest.trim().parse::<f64>() {
                out.target_duration_secs = Some(v);
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-PREFETCH:") {
            let uri = rest.trim();
            if !uri.is_empty() {
                out.prefetch_urls.push(resolve_url(base_url, uri));
            }
        } else if line.starts_with("#EXTINF:") {
            expect_media_uri = true;
        } else if !line.starts_with('#') && expect_media_uri {
            out.media_urls.push(resolve_url(base_url, line));
            expect_media_uri = false;
        }
    }

    out
}

fn extract_first_variant_if_master(body: &str, base_url: &str) -> Option<String> {
    let mut expect_variant = false;
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.starts_with("#EXT-X-STREAM-INF:") {
            expect_variant = true;
        } else if expect_variant && !line.is_empty() && !line.starts_with('#') {
            return Some(resolve_url(base_url, line));
        }
    }
    None
}

/// Strips the query string (`?dna=...`) so segments are deduplicated stably even when a segment
/// graduates from `#EXT-X-PREFETCH` to `#EXTINF` or rotates query tokens.
fn segment_identity(url: &str) -> String {
    url.split('?').next().unwrap_or(url).to_string()
}

fn resolve_url(base_url: &str, uri: &str) -> String {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        return uri.to_string();
    }
    if let Ok(base) = reqwest::Url::parse(base_url)
        && let Ok(joined) = base.join(uri)
    {
        return joined.to_string();
    }
    uri.to_string()
}

/// Spawns a lightweight background task that keeps `mpv` glued to the live edge using subtle,
/// pitch-corrected playback speed adjustments (`1.05x`–`1.10x`), mirroring `hls.js` / Amazon IVS.
pub fn spawn_elastic_catchup(ipc_path: String) -> JoinHandle<()> {
    let ipc = Arc::new(crate::MpvIpc::new(ipc_path));
    tokio::spawn(async move {
        let mut current_speed = 1.0_f64;
        // Let playback stabilize for 1.5s before nudging speed.
        tokio::time::sleep(Duration::from_millis(1500)).await;

        loop {
            tokio::time::sleep(Duration::from_millis(600)).await;

            let paused = match ipc.get_property_bool("pause").await {
                Ok(p) => p,
                Err(_) => continue,
            };

            if paused {
                if (current_speed - 1.0).abs() > 0.001 {
                    let _ = ipc.set_speed(1.0).await;
                    current_speed = 1.0;
                }
                continue;
            }

            let Ok(cache_secs) = ipc.get_property_f64("demuxer-cache-duration").await else {
                continue;
            };

            // Hysteresis thresholds to stay ~0.5-1.1s buffered without oscillating:
            // > 2.2s buffered -> 1.10x catch-up
            // > 1.2s buffered -> 1.05x subtle catch-up (imperceptible with pitch correction)
            // <= 0.65s        -> restore 1.00x normal playback
            let desired_speed = if cache_secs > 2.2 {
                1.10
            } else if cache_secs > 1.2 {
                1.05
            } else if cache_secs <= 0.65 {
                1.0
            } else {
                current_speed
            };

            if (desired_speed - current_speed).abs() > 0.001
                && ipc.set_speed(desired_speed).await.is_ok()
            {
                debug!(
                    "Elastic live catch-up: cache={cache_secs:.2}s speed={desired_speed:.2}x"
                );
                current_speed = desired_speed;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ivs_prefetch_and_extinf_segments() {
        let m3u8 = "\
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:3865
#EXTINF:4.167,live
https://cdn.live-video.net/v1/segment/seg1.ts?dna=abc
#EXTINF:4.167,live
https://cdn.live-video.net/v1/segment/seg2.ts?dna=abc
#EXT-X-PREFETCH:https://cdn.live-video.net/v1/segment/seg3.ts?dna=abc
#EXT-X-PREFETCH:https://cdn.live-video.net/v1/segment/seg4.ts?dna=abc
";
        let parsed = parse_live_playlist(m3u8, "https://cdn.live-video.net/v1/playlist/p.m3u8");
        assert_eq!(parsed.target_duration_secs, Some(6.0));
        assert_eq!(parsed.media_urls.len(), 2);
        assert_eq!(parsed.prefetch_urls.len(), 2);
        assert!(parsed.prefetch_urls[0].contains("seg3.ts"));
        assert!(parsed.prefetch_urls[1].contains("seg4.ts"));
    }

    #[test]
    fn deduplicates_segment_across_query_rotation() {
        let a = "https://cdn.live-video.net/v1/segment/CoED123.ts?dna=tokenA";
        let b = "https://cdn.live-video.net/v1/segment/CoED123.ts?dna=tokenB";
        assert_eq!(segment_identity(a), segment_identity(b));
    }
}
