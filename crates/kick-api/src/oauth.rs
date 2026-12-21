use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

pub const OAUTH_REDIRECT_HOST: &str = "127.0.0.1:48271";
pub const OAUTH_REDIRECT_URI: &str = "http://127.0.0.1:48271/callback";
const AUTH_URL: &str = "https://id.kick.com/oauth/authorize";
const TOKEN_URL: &str = "https://id.kick.com/oauth/token";
const USERS_URL: &str = "https://api.kick.com/public/v1/users";
const CHAT_POST_URL: &str = "https://api.kick.com/public/v1/chat";

#[derive(Debug, Error)]
pub enum OAuthError {
    #[error("Client ID y Client Secret son obligatorios.")]
    MissingCredentials,
    #[error("No se pudo abrir el puerto local {OAUTH_REDIRECT_HOST}: {0}")]
    BindFailed(std::io::Error),
    #[error("No se pudo abrir el navegador: {0}")]
    BrowserFailed(String),
    #[error("Tiempo de espera agotado esperando la autorización en el navegador.")]
    Timeout,
    #[error("Autorización rechazada o inválida: {0}")]
    AuthRejected(String),
    #[error("Error de red con Kick OAuth/API: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Token expirado o no autorizado (401).")]
    Unauthorized,
    #[error("Kick rechazó la solicitud ({status}): {body}")]
    ApiRejected { status: u16, body: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_unix: u64,
    pub username: Option<String>,
}

impl OAuthTokens {
    pub fn is_expiring_soon(&self) -> bool {
        now_unix().saturating_add(60) >= self.expires_at_unix
    }
}

/// Runs the full Kick OAuth 2.1 + PKCE flow using a temporary localhost callback server.
pub async fn run_oauth_login(
    client_id: &str,
    client_secret: &str,
) -> Result<OAuthTokens, OAuthError> {
    let cid = client_id.trim();
    let csec = client_secret.trim();
    if cid.is_empty() || csec.is_empty() {
        return Err(OAuthError::MissingCredentials);
    }

    let (code_verifier, code_challenge) = generate_pkce();
    let state = random_url_token(24);

    let listener = TcpListener::bind(OAUTH_REDIRECT_HOST)
        .await
        .map_err(OAuthError::BindFailed)?;

    let mut auth_url = Url::parse(AUTH_URL).expect("valid auth url");
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", cid)
        .append_pair("redirect_uri", OAUTH_REDIRECT_URI)
        .append_pair("response_type", "code")
        .append_pair("scope", "user:read chat:write")
        .append_pair("code_challenge", &code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state);

    open_in_browser(auth_url.as_str())?;

    let code = wait_for_callback(listener, &state).await?;
    let mut tokens = exchange_code(cid, csec, &code, &code_verifier).await?;
    tokens.username = fetch_current_username(&tokens.access_token).await;
    Ok(tokens)
}

/// Refreshes an expired Kick OAuth access token.
/// If `existing_username` is already known, skips the extra `/public/v1/users` round-trip
/// so chat sending stays fast on the hot path.
pub async fn refresh_access_token_fast(
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
    existing_username: Option<String>,
) -> Result<OAuthTokens, OAuthError> {
    let http = shared_http()?;
    let resp = http
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id.trim()),
            ("client_secret", client_secret.trim()),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await?;

    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(OAuthError::ApiRejected { status, body });
    }

    let raw: TokenResponse = resp.json().await?;
    let mut tokens = OAuthTokens {
        access_token: raw.access_token,
        refresh_token: raw.refresh_token.or_else(|| Some(refresh_token.to_string())),
        expires_at_unix: now_unix().saturating_add(raw.expires_in.unwrap_or(3600)),
        username: existing_username,
    };
    if tokens.username.is_none() {
        tokens.username = fetch_current_username(&tokens.access_token).await;
    }
    Ok(tokens)
}

/// Refreshes an expired Kick OAuth access token.
pub async fn refresh_access_token(
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<OAuthTokens, OAuthError> {
    refresh_access_token_fast(client_id, client_secret, refresh_token, None).await
}

/// Sends a chat message to a Kick channel using the official Public API v1.
/// Returns Kick's `message_id` when present so the caller can reconcile optimistic echoes.
pub async fn send_chat_message(
    access_token: &str,
    broadcaster_user_id: u64,
    content: &str,
) -> Result<Option<String>, OAuthError> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let http = shared_http()?;
    let body = serde_json::json!({
        "type": "user",
        "content": trimmed,
        "broadcaster_user_id": broadcaster_user_id,
    });

    let resp = http
        .post(CHAT_POST_URL)
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .json(&body)
        .send()
        .await?;

    let status = resp.status().as_u16();
    if status == 401 {
        return Err(OAuthError::Unauthorized);
    }
    if !resp.status().is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(OAuthError::ApiRejected { status, body: text });
    }

    let text = resp.text().await.unwrap_or_default();
    Ok(extract_sent_message_id(&text))
}

fn extract_sent_message_id(body: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(body).ok()?;
    val.get("data")
        .and_then(|d| d.get("message_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

async fn exchange_code(
    client_id: &str,
    client_secret: &str,
    code: &str,
    code_verifier: &str,
) -> Result<OAuthTokens, OAuthError> {
    let http = shared_http()?;
    let resp = http
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", OAUTH_REDIRECT_URI),
            ("code_verifier", code_verifier),
            ("code", code),
        ])
        .send()
        .await?;

    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(OAuthError::ApiRejected { status, body });
    }

    let raw: TokenResponse = resp.json().await?;
    Ok(OAuthTokens {
        access_token: raw.access_token,
        refresh_token: raw.refresh_token,
        expires_at_unix: now_unix().saturating_add(raw.expires_in.unwrap_or(3600)),
        username: None,
    })
}

async fn fetch_current_username(access_token: &str) -> Option<String> {
    let http = shared_http().ok()?;
    let resp = http
        .get(USERS_URL)
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: serde_json::Value = resp.json().await.ok()?;
    val.get("data")
        .and_then(|d| d.as_array())
        .and_then(|arr| arr.first())
        .and_then(|u| u.get("name").or_else(|| u.get("username")))
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

async fn wait_for_callback(listener: TcpListener, expected_state: &str) -> Result<String, OAuthError> {
    let accept_res = tokio::time::timeout(Duration::from_secs(180), async move {
        loop {
            let (mut stream, _) = listener
                .accept()
                .await
                .map_err(|e| OAuthError::AuthRejected(e.to_string()))?;

            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let path = first_line.split_whitespace().nth(1).unwrap_or("/");

            if !path.starts_with("/callback") {
                let _ = stream
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }

            let full = format!("http://{OAUTH_REDIRECT_HOST}{path}");
            let parsed = Url::parse(&full)
                .map_err(|e| OAuthError::AuthRejected(format!("URL inválida: {e}")))?;

            let mut code = None;
            let mut state = None;
            let mut error = None;
            for (k, v) in parsed.query_pairs() {
                match k.as_ref() {
                    "code" => code = Some(v.into_owned()),
                    "state" => state = Some(v.into_owned()),
                    "error" | "error_description" => error = Some(v.into_owned()),
                    _ => {}
                }
            }

            if let Some(err) = error {
                let html = callback_html("No se pudo iniciar sesión", &err);
                let _ = write_http_html(&mut stream, &html).await;
                return Err(OAuthError::AuthRejected(err));
            }

            if state.as_deref() != Some(expected_state) {
                let html = callback_html("Error de seguridad", "El parámetro state no coincide.");
                let _ = write_http_html(&mut stream, &html).await;
                return Err(OAuthError::AuthRejected("state mismatch".into()));
            }

            let Some(code) = code else {
                let html = callback_html("Error", "Kick no devolvió el código de autorización.");
                let _ = write_http_html(&mut stream, &html).await;
                return Err(OAuthError::AuthRejected("missing code".into()));
            };

            let html = callback_html(
                "¡Sesión iniciada en Kick Lite!",
                "Ya podés cerrar esta pestaña y volver a la app.",
            );
            let _ = write_http_html(&mut stream, &html).await;
            return Ok(code);
        }
    })
    .await;

    match accept_res {
        Ok(inner) => inner,
        Err(_) => Err(OAuthError::Timeout),
    }
}

async fn write_http_html(stream: &mut tokio::net::TcpStream, html: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html.len(),
        html
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

fn callback_html(title: &str, subtitle: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Kick Lite</title>
<style>body{{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;background:#0d1012;color:#f3f6f8;font-family:'Segoe UI',sans-serif}}
.card{{background:#161a1d;border:1px solid #2f373e;border-radius:14px;padding:28px 36px;text-align:center;max-width:420px}}
h1{{margin:0 0 10px;font-size:20px;color:#53fc18}}p{{margin:0;color:#b8c2cc;font-size:14px}}</style>
</head><body><div class="card"><h1>{title}</h1><p>{subtitle}</p></div></body></html>"#
    )
}

fn open_in_browser(url: &str) -> Result<(), OAuthError> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("rundll32");
        cmd.args(["url.dll,FileProtocolHandler", url]);
        cmd.creation_flags(0x0800_0000);
        cmd.spawn()
            .map_err(|e| OAuthError::BrowserFailed(e.to_string()))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| OAuthError::BrowserFailed(e.to_string()))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| OAuthError::BrowserFailed(e.to_string()))?;
        Ok(())
    }
}

fn shared_http() -> Result<&'static reqwest::Client, OAuthError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let built = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(4)
        .tcp_nodelay(true)
        .build()?;
    Ok(CLIENT.get_or_init(|| built))
}

fn generate_pkce() -> (String, String) {
    let verifier = random_url_token(48);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest);
    (verifier, challenge)
}

fn random_url_token(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    let _ = getrandom::getrandom(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_generates_valid_s256_pair() {
        let (verifier, challenge) = generate_pkce();
        assert!(verifier.len() >= 43);
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
    }

    #[test]
    fn extracts_message_id_from_kick_chat_response() {
        let body = r#"{"data":{"is_sent":true,"message_id":"msg-abc-123"},"message":"ok"}"#;
        assert_eq!(extract_sent_message_id(body).as_deref(), Some("msg-abc-123"));
        assert_eq!(extract_sent_message_id(r#"{"data":{}}"#), None);
        assert_eq!(extract_sent_message_id("not json"), None);
    }

    #[test]
    fn shared_http_client_is_singleton_pooled() {
        let a = shared_http().unwrap() as *const reqwest::Client;
        let b = shared_http().unwrap() as *const reqwest::Client;
        assert_eq!(a, b);
    }
}
