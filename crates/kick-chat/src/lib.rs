pub mod feed;
pub mod seventv;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, warn};

pub use feed::{ChatFeedReconciler, DeliveryState, ReconcileAction};
pub use seventv::{ChatSegment, EmoteInfo, EmoteSet, parse_message_segments};

const FALLBACK_PUSHER_KEY: &str = "34bf7a0ff419a2a775b9";
const FALLBACK_PUSHER_CLUSTER: &str = "us2";

/// Contract C2: Detect silent/half-open WebSocket drops within <= 18 seconds
/// (12s idle before sending `pusher:ping` + 6s pong timeout, down from 40s).
pub const KEEPALIVE_IDLE_SECS: u64 = 12;
pub const KEEPALIVE_PONG_TIMEOUT_SECS: u64 = 6;

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub id: String,
    pub sender: String,
    pub color: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone)]
pub enum ChatEvent {
    Connected,
    Disconnected(String),
    Message(ChatMessage),
}

/// Spawns a lightweight, auto-reconnecting background WebSocket task subscribed to a Kick chatroom.
pub fn spawn_chat_listener(
    channel_id: Option<u64>,
    chatroom_id: u64,
    tx: mpsc::UnboundedSender<ChatEvent>,
) -> JoinHandle<()> {
    spawn_chat_listener_with_wakeup(channel_id, chatroom_id, tx, Arc::new(|| {}))
}

/// Same as `spawn_chat_listener`, but invokes `on_event` (e.g., `ctx.request_repaint()`) on every
/// emitted `ChatEvent` so the UI renders incoming messages in < 1 ms instead of waiting for a timer.
pub fn spawn_chat_listener_with_wakeup(
    channel_id: Option<u64>,
    chatroom_id: u64,
    tx: mpsc::UnboundedSender<ChatEvent>,
    on_event: Arc<dyn Fn() + Send + Sync>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut backoff_secs: u64 = 1;
        let channel_name = format!("chatrooms.{chatroom_id}.v2");
        let mut cached_creds: Option<(String, String)> = None;

        let emit = |ev: ChatEvent| -> bool {
            let ok = tx.send(ev).is_ok();
            if ok {
                on_event();
            }
            ok
        };

        loop {
            if tx.is_closed() {
                break;
            }

            let (app_key, cluster) = match &cached_creds {
                Some(c) => c.clone(),
                None => {
                    let creds = negotiate_pusher_credentials(channel_id).await;
                    cached_creds = Some(creds.clone());
                    creds
                }
            };
            let ws_url = format!(
                "wss://ws-{cluster}.pusher.com/app/{app_key}?protocol=7&client=js&version=8.4.0-rc2&flash=false"
            );
            debug!("Connecting to Kick Pusher chat: {ws_url} (chatroom {chatroom_id})");

            let ws_stream = match tokio::time::timeout(
                Duration::from_secs(10),
                connect_async(&ws_url),
            )
            .await
            {
                Ok(Ok((stream, _))) => stream,
                Ok(Err(err)) => {
                    warn!("Kick chat connect error: {err}");
                    // Force fresh credential negotiation on next attempt in case key rotated
                    cached_creds = None;
                    if !emit(ChatEvent::Disconnected(format!(
                        "Reconectando ({backoff_secs}s)..."
                    ))) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(10);
                    continue;
                }
                Err(_) => {
                    warn!("Kick chat connect timeout");
                    cached_creds = None;
                    if !emit(ChatEvent::Disconnected(format!(
                        "Timeout, reintentando ({backoff_secs}s)..."
                    ))) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(10);
                    continue;
                }
            };

            let (mut write, mut read) = ws_stream.split();
            let mut subscribed = false;
            let mut awaiting_pong = false;

            // Tight Pusher keepalive: 12s idle -> pusher:ping -> 6s pong timeout (<= 18s total).
            loop {
                let timeout_dur = if awaiting_pong {
                    Duration::from_secs(KEEPALIVE_PONG_TIMEOUT_SECS)
                } else {
                    Duration::from_secs(KEEPALIVE_IDLE_SECS)
                };

                tokio::select! {
                    biased;
                    frame_opt = read.next() => {
                        let Some(frame) = frame_opt else {
                            let _ = emit(ChatEvent::Disconnected("Reconectando...".into()));
                            break;
                        };
                        awaiting_pong = false;

                        match frame {
                            Ok(WsMessage::Text(txt)) => {
                                let Ok(env) = serde_json::from_str::<PusherEnvelope>(&txt) else {
                                    continue;
                                };

                                if env.event == "pusher:connection_established" && !subscribed {
                                    let subscribe_msg = json!({
                                        "event": "pusher:subscribe",
                                        "data": {
                                            "auth": "",
                                            "channel": channel_name
                                        }
                                    });
                                    if let Err(err) = write
                                        .send(WsMessage::Text(subscribe_msg.to_string().into()))
                                        .await
                                    {
                                        warn!("Error subscribing to chat: {err}");
                                        let _ = emit(ChatEvent::Disconnected("Reconectando...".into()));
                                        break;
                                    }
                                    subscribed = true;
                                    continue;
                                }

                                if env.event == "pusher_internal:subscription_succeeded" {
                                    backoff_secs = 1;
                                    if !emit(ChatEvent::Connected) {
                                        return;
                                    }
                                    continue;
                                }

                                if env.event == "pusher:error" || env.event == "pusher:subscription_error" {
                                    let msg = env
                                        .data
                                        .get("message")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("Error de Pusher");
                                    warn!("Pusher error ({}): {msg}", env.event);
                                    cached_creds = None;
                                    let _ = emit(ChatEvent::Disconnected(format!(
                                        "{msg} — reconectando..."
                                    )));
                                    break;
                                }

                                if env.event == "pusher:ping" {
                                    let _ = write
                                        .send(WsMessage::Text(
                                            r#"{"event":"pusher:pong","data":{}}"#.into(),
                                        ))
                                        .await;
                                    continue;
                                }

                                if env.event == "pusher:pong" {
                                    continue;
                                }

                                if env.event == "App\\Events\\ChatMessageEvent"
                                    && let Some(raw_data) = env.data.as_str()
                                    && let Ok(parsed) = serde_json::from_str::<KickChatPayload>(raw_data)
                                {
                                    let msg = ChatMessage {
                                        id: parsed.id,
                                        sender: parsed.sender.username,
                                        color: parsed.sender.identity.and_then(|i| i.color),
                                        content: parsed.content,
                                    };
                                    if !emit(ChatEvent::Message(msg)) {
                                        return;
                                    }
                                }
                            }
                            Ok(WsMessage::Ping(payload)) => {
                                let _ = write.send(WsMessage::Pong(payload)).await;
                            }
                            Ok(WsMessage::Close(frame)) => {
                                let reason = frame
                                    .map(|f| f.reason.to_string())
                                    .filter(|r| !r.is_empty())
                                    .unwrap_or_else(|| "Reconectando...".into());
                                warn!("Kick chat WS closed: {reason}");
                                let _ = emit(ChatEvent::Disconnected(reason));
                                break;
                            }
                            Err(err) => {
                                warn!("Kick chat WS error: {err}");
                                let _ = emit(ChatEvent::Disconnected("Reconectando...".into()));
                                break;
                            }
                            _ => {}
                        }
                    }
                    _ = tokio::time::sleep(timeout_dur) => {
                        if tx.is_closed() {
                            return;
                        }
                        if awaiting_pong {
                            warn!("Kick chat pong timeout — forcing reconnect");
                            let _ = emit(ChatEvent::Disconnected("Reconectando...".into()));
                            break;
                        }
                        if write
                            .send(WsMessage::Text(r#"{"event":"pusher:ping","data":{}}"#.into()))
                            .await
                            .is_err()
                        {
                            let _ = emit(ChatEvent::Disconnected("Reconectando...".into()));
                            break;
                        }
                        awaiting_pong = true;
                    }
                }
            }

            if tx.is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
            backoff_secs = (backoff_secs * 2).min(10);
        }
    })
}

fn negotiate_http_client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(4))
                .timeout(Duration::from_secs(6))
                .pool_max_idle_per_host(2)
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
                .build()
                .ok()
        })
        .as_ref()
}

async fn negotiate_pusher_credentials(channel_id: Option<u64>) -> (String, String) {
    let url = match channel_id {
        Some(id) => format!("https://web.kick.com/api/v1/realtime/channels/{id}/chat/connection"),
        None => "https://web.kick.com/api/v1/realtime/connection".to_string(),
    };

    let client_id = make_pseudo_uuid();
    let payload = json!({
        "client": { "id": client_id, "type": "web" },
        "capabilities": {
            "accepted_providers": [{ "provider": "pusher" }]
        }
    });

    if let Some(http) = negotiate_http_client()
        && let Ok(resp) = http.post(&url).json(&payload).send().await
        && resp.status().is_success()
        && let Ok(parsed) = resp.json::<RealtimeConnectionResponse>().await
        && let Some((key, cluster)) = extract_pusher_creds(parsed)
    {
        return (key, cluster);
    }

    (
        FALLBACK_PUSHER_KEY.to_string(),
        FALLBACK_PUSHER_CLUSTER.to_string(),
    )
}

fn extract_pusher_creds(resp: RealtimeConnectionResponse) -> Option<(String, String)> {
    let conns = resp.data?.connections?;
    for c in conns {
        if c.provider.as_deref() == Some("pusher")
            && let Some(creds) = c.credentials
            && let (Some(key), Some(cluster)) = (creds.app_key, creds.cluster)
            && !key.is_empty()
            && !cluster.is_empty()
        {
            return Some((key, cluster));
        }
    }
    None
}

fn make_pseudo_uuid() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let mixed = nanos ^ (pid.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let a = (mixed & 0xFFFF_FFFF) as u32;
    let b = ((mixed >> 32) & 0xFFFF) as u16;
    let c = (((mixed >> 48) & 0x0FFF) as u16) | 0x4000;
    let d = (((mixed >> 60) & 0x3FFF) as u16) | 0x8000;
    let e = ((mixed >> 74) & 0xFFFF_FFFF_FFFF) as u64;
    format!("{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e:012x}")
}

#[derive(Debug, Deserialize)]
struct RealtimeConnectionResponse {
    data: Option<RealtimeConnectionData>,
}

#[derive(Debug, Deserialize)]
struct RealtimeConnectionData {
    connections: Option<Vec<RealtimeConnection>>,
}

#[derive(Debug, Deserialize)]
struct RealtimeConnection {
    provider: Option<String>,
    credentials: Option<PusherCredentials>,
}

#[derive(Debug, Deserialize)]
struct PusherCredentials {
    app_key: Option<String>,
    cluster: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PusherEnvelope {
    event: String,
    #[serde(default)]
    data: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct KickChatPayload {
    id: String,
    content: String,
    sender: KickSender,
}

#[derive(Debug, Deserialize)]
struct KickSender {
    username: String,
    identity: Option<KickIdentity>,
}

#[derive(Debug, Deserialize)]
struct KickIdentity {
    color: Option<String>,
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn c2_keepalive_detects_dead_socket_within_18_seconds() {
        const { assert!(KEEPALIVE_IDLE_SECS <= 12) };
        const { assert!(KEEPALIVE_PONG_TIMEOUT_SECS <= 6) };
        const { assert!(KEEPALIVE_IDLE_SECS + KEEPALIVE_PONG_TIMEOUT_SECS <= 18) };
    }
}
