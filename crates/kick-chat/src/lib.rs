pub mod seventv;

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, warn};

pub use seventv::{ChatSegment, EmoteInfo, EmoteSet, parse_message_segments};

const FALLBACK_PUSHER_KEY: &str = "34bf7a0ff419a2a775b9";
const FALLBACK_PUSHER_CLUSTER: &str = "us2";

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

/// Spawns a lightweight background WebSocket task subscribed to a Kick chatroom.
/// Automatically negotiates the current Pusher app_key & cluster from Kick's realtime API.
pub fn spawn_chat_listener(
    channel_id: Option<u64>,
    chatroom_id: u64,
    tx: mpsc::UnboundedSender<ChatEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let (app_key, cluster) = negotiate_pusher_credentials(channel_id).await;
        let ws_url = format!(
            "wss://ws-{cluster}.pusher.com/app/{app_key}?protocol=7&client=js&version=8.4.0-rc2&flash=false"
        );
        debug!("Connecting to Kick Pusher chat: {ws_url} (chatroom {chatroom_id})");

        let (ws_stream, _) = match connect_async(&ws_url).await {
            Ok(pair) => pair,
            Err(err) => {
                let _ = tx.send(ChatEvent::Disconnected(format!(
                    "Error conectando al chat: {err}"
                )));
                return;
            }
        };

        let (mut write, mut read) = ws_stream.split();
        let channel_name = format!("chatrooms.{chatroom_id}.v2");
        let mut subscribed = false;

        while let Some(frame) = read.next().await {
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
                            let _ = tx.send(ChatEvent::Disconnected(format!(
                                "Error suscribiendo al chat: {err}"
                            )));
                            return;
                        }
                        subscribed = true;
                        let _ = tx.send(ChatEvent::Connected);
                        continue;
                    }

                    if env.event == "pusher:error" {
                        let msg = env
                            .data
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Error de Pusher");
                        let _ = tx.send(ChatEvent::Disconnected(msg.to_string()));
                        continue;
                    }

                    if env.event == "pusher:ping" {
                        let _ = write
                            .send(WsMessage::Text(r#"{"event":"pusher:pong","data":{}}"#.into()))
                            .await;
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
                        if tx.send(ChatEvent::Message(msg)).is_err() {
                            break;
                        }
                    }
                }
                Ok(WsMessage::Close(frame)) => {
                    let reason = frame
                        .map(|f| f.reason.to_string())
                        .filter(|r| !r.is_empty())
                        .unwrap_or_else(|| "Chat desconectado.".into());
                    let _ = tx.send(ChatEvent::Disconnected(reason));
                    break;
                }
                Err(err) => {
                    warn!("Kick chat WS error: {err}");
                    let _ = tx.send(ChatEvent::Disconnected(format!("Conexión perdida: {err}")));
                    break;
                }
                _ => {}
            }
        }
    })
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

    if let Ok(http) = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .build()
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
