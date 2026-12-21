#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod embed;
mod emotes;
mod telemetry;
mod theme;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Button, Color32, ColorImage, ComboBox, CornerRadius, Frame, Image, Key, Layout,
    Margin, RichText, ScrollArea, Sense, Stroke, TextEdit, TextureHandle, TextureOptions, Ui, Vec2,
    ViewportCommand,
};
use kick_api::oauth::{
    OAUTH_REDIRECT_URI, OAuthError, OAuthTokens, refresh_access_token_fast, run_oauth_login,
    send_chat_message,
};
use kick_api::{ChannelInfo, KickClient, KickError, StreamQuality, normalize_slug, select_quality};
use kick_chat::{
    ChatEvent, ChatFeedReconciler, ChatMessage, ChatSegment, EmoteInfo, EmoteSet, ReconcileAction,
    parse_message_segments, spawn_chat_listener_with_wakeup,
};
use player::{LowRamProfile, MpvIpc, MpvPlayer, RamMonitor, RamSnapshot};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;

use crate::config::AppConfig;
use crate::embed::EmbeddedVideoHost;
use crate::emotes::{DecodedEmote, UploadedEmote, decode_emote};

const QUALITY_PRESETS: &[&str] = &["best", "1080p", "720p", "480p", "360p", "worst"];
const CACHE_PRESETS: &[u32] = &[4, 8, 12, 20];
const MAX_CHAT_MESSAGES: usize = 150;
const MAX_CACHED_EMOTES: usize = 220;

const TOP_BAR_HEIGHT: f32 = 48.0;
const BOTTOM_BAR_HEIGHT: f32 = 76.0;
const MINI_BAR_HEIGHT: f32 = 40.0;
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn load_app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(APP_ICON_PNG).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

pub fn main() -> eframe::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .without_time()
        .init();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Kick Lite")
        .with_inner_size([1280.0, 740.0])
        .with_min_inner_size([360.0, 240.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Kick Lite",
        options,
        Box::new(|cc| Ok(Box::new(KickApp::new(cc)))),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Chat,
    Favorites,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmotePickerTab {
    SevenTv,
    Kick,
}

struct ChannelPreview {
    info: ChannelInfo,
    thumbnail: Option<TextureHandle>,
}

#[derive(Debug, Clone)]
struct ActiveStream {
    info: ChannelInfo,
    qualities: Vec<StreamQuality>,
    selected_quality_idx: usize,
    ipc_path: String,
    pid: Option<u32>,
    audio_only: bool,
}

#[derive(Debug, Clone)]
struct RenderedChatMessage {
    sender: String,
    color: Color32,
    segments: Vec<ChatSegment>,
    pending: bool,
}

enum AppEvent {
    StreamLoaded(Result<(ActiveStream, EmoteSet), String>),
    PlaybackStopped,
    MetadataRefreshed(ChannelInfo),
    PreviewLoaded(String, Option<(ChannelInfo, Option<ColorImage>)>),
    EmoteFetched(String, Option<DecodedEmote>),
    OAuthFinished(Result<OAuthTokens, String>),
    ChatMessageSent {
        local_id: u64,
        raw_input: String,
        result: Result<(Option<OAuthTokens>, Option<String>), String>,
    },
    FollowedImported(Result<Vec<String>, String>),
    PlayerExited(Option<u32>),
}

struct KickApp {
    rt: Arc<tokio::runtime::Runtime>,
    event_tx: mpsc::UnboundedSender<AppEvent>,
    event_rx: mpsc::UnboundedReceiver<AppEvent>,

    client: KickClient,
    http_emotes: reqwest::Client,
    config: AppConfig,

    channel_input: String,
    loading: bool,
    loading_target: Option<String>,
    status_message: Option<String>,
    error_message: Option<String>,
    active: Option<ActiveStream>,
    player_handle: Arc<Mutex<Option<MpvPlayer>>>,
    video_host: Option<EmbeddedVideoHost>,
    last_video_bounds: Option<(i32, i32, i32, i32)>,
    last_video_visible: bool,

    fullscreen: bool,
    last_video_press: Option<Instant>,
    last_fs_toggle: Option<Instant>,
    sidebar_open: bool,
    sidebar_tab: SidebarTab,

    ram_monitor: RamMonitor,
    ram_snapshot: RamSnapshot,
    last_ram_tick: Instant,
    last_metadata_tick: Instant,
    last_previews_tick: Instant,

    paused: bool,
    muted: bool,
    volume: f64,
    video_zoom: f64,

    // Chat + 7TV state
    chat_rx: Option<mpsc::UnboundedReceiver<ChatEvent>>,
    chat_task: Option<JoinHandle<()>>,
    chat_connected: bool,
    chat_status: String,
    chat_messages: VecDeque<RenderedChatMessage>,
    chat_reconciler: ChatFeedReconciler,
    chat_autoscroll: bool,
    emote_set: EmoteSet,
    emote_cache: HashMap<String, UploadedEmote>,
    emote_order: VecDeque<String>,
    emote_inflight: HashSet<String>,
    emote_failed: HashMap<String, Instant>,
    has_animated_emotes: bool,
    anim_start: Instant,

    // OAuth & chat sending state
    auth_in_progress: bool,
    auth_status: Option<String>,
    oauth_setup_open: bool,
    redirect_copied: bool,
    advanced_import_open: bool,
    chat_input: String,
    chat_sending: bool,
    chat_send_error: Option<String>,

    // Emote picker state
    emote_picker_open: bool,
    emote_picker_tab: EmotePickerTab,
    emote_picker_query: String,
    emote_picker_page: usize,

    // Emote Tab / arrow autocomplete state
    emote_ac_open: bool,
    emote_ac_idx: usize,
    emote_ac_last_token: String,

    // Live channel previews (favorites + history thumbnails)
    channel_previews: HashMap<String, ChannelPreview>,
    previews_inflight: usize,

    // One-time followed channels import (never persisted to disk)
    import_token_input: String,
    import_bulk_input: String,
    import_in_progress: bool,
    import_status: Option<String>,
}

impl KickApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply_theme(&cc.egui_ctx);

        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("failed to initialize tokio runtime"),
        );

        let (event_tx, event_rx) = mpsc::unbounded_channel();

        let video_host = cc
            .window_handle()
            .ok()
            .and_then(|handle| match handle.as_raw() {
                RawWindowHandle::Win32(h) => EmbeddedVideoHost::create(h.hwnd.get()),
                _ => None,
            });

        let config = AppConfig::load();
        let client = KickClient::new().expect("failed to initialize HTTP client");
        let http_emotes = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(6)
            .build()
            .expect("failed to initialize emote HTTP client");

        let mut ram_monitor = RamMonitor::new(None);
        let ram_snapshot = ram_monitor.sample();
        let saved_volume = config.last_volume.clamp(0.0, 100.0);

        // Pre-warm bundled mpv extraction in background
        rt.spawn_blocking(player::profile::detect_mpv_binary);

        let now = Instant::now();
        let mut app = Self {
            rt,
            event_tx,
            event_rx,
            client,
            http_emotes,
            config,
            channel_input: String::new(),
            loading: false,
            loading_target: None,
            status_message: Some("Ingresá un canal de Kick arriba para empezar.".into()),
            error_message: None,
            active: None,
            player_handle: Arc::new(Mutex::new(None)),
            video_host,
            last_video_bounds: None,
            last_video_visible: false,
            fullscreen: false,
            last_video_press: None,
            last_fs_toggle: None,
            sidebar_open: true,
            sidebar_tab: match std::env::var("KICK_LITE_START_TAB").ok().as_deref() {
                Some("sys") => SidebarTab::Settings,
                Some("favs") => SidebarTab::Favorites,
                _ => SidebarTab::Chat,
            },
            ram_monitor,
            ram_snapshot,
            last_ram_tick: now,
            last_metadata_tick: now,
            last_previews_tick: now,
            paused: false,
            muted: false,
            volume: saved_volume,
            video_zoom: 0.0,
            chat_rx: None,
            chat_task: None,
            chat_connected: false,
            chat_status: "Sin chat".into(),
            chat_messages: VecDeque::with_capacity(MAX_CHAT_MESSAGES),
            chat_reconciler: ChatFeedReconciler::new(MAX_CHAT_MESSAGES),
            chat_autoscroll: true,
            emote_set: EmoteSet::default(),
            emote_cache: HashMap::new(),
            emote_order: VecDeque::with_capacity(MAX_CACHED_EMOTES),
            emote_inflight: HashSet::new(),
            emote_failed: HashMap::new(),
            has_animated_emotes: false,
            anim_start: now,
            auth_in_progress: false,
            auth_status: None,
            oauth_setup_open: std::env::var("KICK_LITE_EXPAND_SYS").is_ok(),
            redirect_copied: false,
            advanced_import_open: std::env::var("KICK_LITE_EXPAND_SYS").is_ok(),
            chat_input: String::new(),
            chat_sending: false,
            chat_send_error: None,
            emote_picker_open: false,
            emote_picker_tab: EmotePickerTab::SevenTv,
            emote_picker_query: String::new(),
            emote_picker_page: 0,
            emote_ac_open: false,
            emote_ac_idx: 0,
            emote_ac_last_token: String::new(),
            channel_previews: HashMap::new(),
            previews_inflight: 0,
            import_token_input: String::new(),
            import_bulk_input: String::new(),
            import_in_progress: false,
            import_status: None,
        };

        app.trigger_refresh_previews(&cc.egui_ctx);
        app
    }

    fn set_video_visible(&mut self, visible: bool) {
        if self.last_video_visible != visible {
            if let Some(host) = &self.video_host {
                host.set_visible(visible);
            }
            self.last_video_visible = visible;
        }
    }

    fn sync_video_rect(&mut self, ctx: &egui::Context, rect: egui::Rect) {
        let ppp = ctx.pixels_per_point();
        let bounds = (
            (rect.left() * ppp).round().max(0.0) as i32,
            (rect.top() * ppp).round().max(0.0) as i32,
            (rect.width() * ppp).round().max(1.0) as i32,
            (rect.height() * ppp).round().max(1.0) as i32,
        );
        if self.last_video_bounds != Some(bounds) {
            if let Some(host) = &self.video_host {
                host.set_bounds(bounds.0, bounds.1, bounds.2, bounds.3);
            }
            self.last_video_bounds = Some(bounds);
        }
        self.set_video_visible(true);
    }

    fn disconnect_chat(&mut self) {
        if let Some(task) = self.chat_task.take() {
            task.abort();
        }
        self.chat_rx = None;
        self.chat_connected = false;
    }

    fn reset_chat_state(&mut self) {
        self.disconnect_chat();
        self.chat_messages.clear();
        self.chat_reconciler.clear();
        self.chat_status = "Sin chat".into();
        self.emote_picker_open = false;
        self.emote_picker_query.clear();
        self.emote_picker_page = 0;
        self.emote_ac_open = false;
        self.emote_ac_idx = 0;
        self.emote_ac_last_token.clear();
        self.chat_send_error = None;
    }

    fn connect_chat(&mut self, ctx: &egui::Context, channel_id: Option<u64>, chatroom_id: u64) {
        self.disconnect_chat();
        let (tx, rx) = mpsc::unbounded_channel();
        // Wake up egui immediately whenever any Pusher ChatEvent arrives (< 1 ms latency)
        let ctx_wake = ctx.clone();
        let on_event: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx_wake.request_repaint());
        let _guard = self.rt.enter();
        let handle = spawn_chat_listener_with_wakeup(channel_id, chatroom_id, tx, on_event);
        self.chat_rx = Some(rx);
        self.chat_task = Some(handle);
        self.chat_status = "Conectando...".into();
        ctx.request_repaint();
    }

    fn spawn_emote_fetch(&mut self, ctx: &egui::Context, key: &str, url: &str, animated: bool) {
        if self.emote_cache.contains_key(key) || self.emote_inflight.contains(key) {
            return;
        }
        if let Some(&failed_at) = self.emote_failed.get(key)
            && failed_at.elapsed() < Duration::from_secs(300)
        {
            return;
        }
        self.emote_inflight.insert(key.to_string());
        let key_owned = key.to_string();
        let url_owned = url.to_string();
        let http = self.http_emotes.clone();
        let tx = self.event_tx.clone();
        let ctx_clone = ctx.clone();

        self.rt.spawn(async move {
            let mut candidates = vec![url_owned.clone()];
            if let Some(stem) = url_owned.strip_suffix(".webp") {
                candidates.push(format!("{stem}.gif"));
                candidates.push(format!("{stem}.png"));
            } else if let Some(stem) = url_owned.strip_suffix(".gif") {
                candidates.push(format!("{stem}.webp"));
                candidates.push(format!("{stem}.png"));
            }

            let mut decoded = None;
            for cand in candidates {
                let bytes = match http.get(&cand).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        resp.bytes().await.ok().map(|b| b.to_vec())
                    }
                    _ => None,
                };
                if let Some(raw) = bytes
                    && let Some(em) =
                        tokio::task::spawn_blocking(move || decode_emote(raw, animated))
                            .await
                            .ok()
                            .flatten()
                {
                    decoded = Some(em);
                    break;
                }
            }
            let _ = tx.send(AppEvent::EmoteFetched(key_owned, decoded));
            ctx_clone.request_repaint();
        });
    }

    fn queue_emote_downloads(&mut self, ctx: &egui::Context, segments: &[ChatSegment]) {
        for seg in segments {
            if let ChatSegment::Emote {
                key,
                url,
                animated,
                ..
            } = seg
            {
                self.spawn_emote_fetch(ctx, key, url, *animated);
            }
        }
    }

    fn queue_emote_info_downloads(&mut self, ctx: &egui::Context, items: &[EmoteInfo]) {
        for item in items {
            self.spawn_emote_fetch(ctx, &item.key, &item.url, item.animated);
        }
    }

    fn picker_page_items(&self) -> (Vec<EmoteInfo>, usize, usize) {
        const PAGE_SIZE: usize = 35;
        let (items, total) = match self.emote_picker_tab {
            EmotePickerTab::SevenTv => self.emote_set.list_7tv_page(
                &self.emote_picker_query,
                self.emote_picker_page,
                PAGE_SIZE,
            ),
            EmotePickerTab::Kick => self.emote_set.list_kick_page(
                &self.emote_picker_query,
                self.emote_picker_page,
                PAGE_SIZE,
            ),
        };
        let total_pages = total.div_ceil(PAGE_SIZE).max(1);
        (items, total, total_pages)
    }

    fn refresh_picker_emote_thumbs(&mut self, ctx: &egui::Context) {
        if !self.emote_picker_open {
            return;
        }
        let (items, _, _) = self.picker_page_items();
        self.queue_emote_info_downloads(ctx, &items);
    }

    fn push_chat_message(&mut self, ctx: &egui::Context, msg: ChatMessage) {
        let action = self
            .chat_reconciler
            .reconcile_incoming(&msg.id, &msg.sender, &msg.content);
        match action {
            ReconcileAction::IgnoreDuplicate => return,
            ReconcileAction::UpdateInPlace(idx) => {
                let segments = parse_message_segments(&msg.content, &self.emote_set);
                self.queue_emote_downloads(ctx, &segments);
                if let Some(existing) = self.chat_messages.get_mut(idx) {
                    existing.sender = msg.sender;
                    existing.color = theme::parse_hex_color(msg.color.as_deref());
                    existing.segments = segments;
                    existing.pending = false;
                }
                return;
            }
            ReconcileAction::Append => {}
        }

        let segments = parse_message_segments(&msg.content, &self.emote_set);
        self.queue_emote_downloads(ctx, &segments);

        if self.chat_messages.len() >= MAX_CHAT_MESSAGES {
            self.chat_messages.pop_front();
        }
        self.chat_messages.push_back(RenderedChatMessage {
            sender: msg.sender,
            color: theme::parse_hex_color(msg.color.as_deref()),
            segments,
            pending: false,
        });
    }

    fn launch_channel(&mut self, ctx: &egui::Context, raw_input: String) {
        let target = raw_input.trim().to_string();
        if target.is_empty() || self.loading {
            return;
        }

        self.channel_input = target.clone();
        self.loading = true;
        self.loading_target = Some(target.clone());
        self.active = None;
        self.ram_monitor.set_player_pid(None);
        self.error_message = None;
        self.status_message = Some(format!("Cargando '{target}' y 7TV..."));
        self.sidebar_tab = SidebarTab::Chat;
        self.reset_chat_state();
        self.chat_status = "Conectando...".into();
        self.set_video_visible(false);

        let client = self.client.clone();
        let handle = Arc::clone(&self.player_handle);
        let quality_pref = self.config.default_quality.clone();
        let max_cache_mb = self.config.max_cache_mb;
        let low_latency = self.config.low_latency;
        let no_osc = self.config.no_osc;
        let audio_only = self.config.audio_only;
        let initial_volume = self.volume;
        let embed_wid = if audio_only {
            None
        } else {
            self.video_host.as_ref().map(|h| h.hwnd())
        };
        let tx = self.event_tx.clone();
        let ctx_clone = ctx.clone();

        self.rt.spawn(async move {
            let result = async {
                if let Some(mut old) = handle.lock().await.take() {
                    old.stop().await;
                }

                let info = client
                    .resolve_channel(&target)
                    .await
                    .map_err(|e| friendly_kick_error(&e, &target))?;

                if !info.is_live {
                    return Err(format!(
                        "El canal '{}' no está en vivo en este momento.",
                        info.username
                    ));
                }

                let playback_url = info.playback_url.as_deref().ok_or_else(|| {
                    format!("El canal '{}' no está en vivo en este momento.", info.username)
                })?;

                let (qualities_res, emote_set) = tokio::join!(
                    client.fetch_qualities(playback_url),
                    EmoteSet::fetch_for_channel(&info.slug, info.user_id),
                );

                let qualities =
                    qualities_res.map_err(|e| friendly_hls_error(&e, &info.username))?;
                let selected = select_quality(&qualities, &quality_pref).ok_or_else(|| {
                    format!(
                        "No se pudo obtener la señal de '{}'. Probá de nuevo en unos segundos.",
                        info.username
                    )
                })?;

                let selected_idx = qualities
                    .iter()
                    .position(|q| q.url == selected.url)
                    .unwrap_or(0);

                let profile = LowRamProfile {
                    demuxer_max_bytes_mib: max_cache_mb,
                    demuxer_max_back_bytes_mib: 1,
                    low_latency,
                    disable_osc: no_osc,
                    audio_only,
                    initial_volume,
                    embed_wid,
                    window_title: Some(format!(
                        "kick-lite — {} [{}]",
                        info.username, selected.label
                    )),
                    ..LowRamProfile::default()
                };

                let mpv = MpvPlayer::spawn(&selected.url, &profile)
                    .await
                    .map_err(|e| friendly_player_error(&e.to_string()))?;

                let pid = mpv.pid();
                let ipc_path = mpv.ipc_path().to_string();
                *handle.lock().await = Some(mpv);

                Ok((
                    ActiveStream {
                        info,
                        qualities,
                        selected_quality_idx: selected_idx,
                        ipc_path,
                        pid,
                        audio_only,
                    },
                    emote_set,
                ))
            }
            .await;

            let _ = tx.send(AppEvent::StreamLoaded(result));
            ctx_clone.request_repaint();
        });
    }

    fn stop_playback(&mut self, ctx: &egui::Context) {
        self.reset_chat_state();
        self.set_video_visible(false);
        if self.fullscreen {
            self.fullscreen = false;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
        self.active = None;
        self.paused = false;
        self.muted = false;
        self.video_zoom = 0.0;
        self.ram_monitor.set_player_pid(None);
        self.status_message = Some("Ingresá un canal de Kick arriba para empezar.".into());

        let handle = Arc::clone(&self.player_handle);
        let tx = self.event_tx.clone();
        let ctx_clone = ctx.clone();
        self.rt.spawn(async move {
            if let Some(mut mpv) = handle.lock().await.take() {
                mpv.stop().await;
            }
            let _ = tx.send(AppEvent::PlaybackStopped);
            ctx_clone.request_repaint();
        });
    }

    fn switch_quality(&mut self, idx: usize) {
        if let Some(stream) = &mut self.active
            && let Some(q) = stream.qualities.get(idx).cloned()
        {
            stream.selected_quality_idx = idx;
            let handle = Arc::clone(&self.player_handle);
            self.rt.spawn(async move {
                let mut guard = handle.lock().await;
                if let Some(mpv) = guard.as_mut() {
                    let _ = mpv.switch_url(&q.url).await;
                }
            });
        }
    }

    fn sync_live_edge(&mut self) {
        if let Some(stream) = &self.active
            && let Some(q) = stream.qualities.get(stream.selected_quality_idx).cloned()
        {
            self.paused = false;
            let handle = Arc::clone(&self.player_handle);
            self.rt.spawn(async move {
                let mut guard = handle.lock().await;
                if let Some(mpv) = guard.as_mut() {
                    let _ = mpv.switch_url(&q.url).await;
                    let ipc = MpvIpc::new(mpv.ipc_path().to_string());
                    let _ = ipc.set_pause(false).await;
                }
            });
        }
    }

    fn toggle_pause(&mut self) {
        if let Some(stream) = &self.active {
            self.paused = !self.paused;
            let paused = self.paused;
            let ipc_path = stream.ipc_path.clone();
            let low_latency = self.config.low_latency;
            let current_url = stream
                .qualities
                .get(stream.selected_quality_idx)
                .map(|q| q.url.clone());
            let handle = Arc::clone(&self.player_handle);
            self.rt.spawn(async move {
                if !paused
                    && low_latency
                    && let Some(url) = current_url
                {
                    let mut guard = handle.lock().await;
                    if let Some(mpv) = guard.as_mut() {
                        let _ = mpv.switch_url(&url).await;
                        let ipc = MpvIpc::new(mpv.ipc_path().to_string());
                        let _ = ipc.set_pause(false).await;
                        return;
                    }
                }
                let ipc = MpvIpc::new(ipc_path);
                let _ = ipc.set_pause(paused).await;
            });
        }
    }

    fn toggle_mute(&mut self) {
        if let Some(stream) = &self.active {
            self.muted = !self.muted;
            let ipc_path = stream.ipc_path.clone();
            self.rt.spawn(async move {
                let ipc = MpvIpc::new(ipc_path);
                let _ = ipc.toggle_mute().await;
            });
        }
    }

    fn set_volume(&mut self, vol: f64) {
        let clamped = vol.clamp(0.0, 100.0).round();
        if (clamped - self.volume).abs() < 0.1 {
            return;
        }
        self.volume = clamped;
        self.config.last_volume = clamped;
        self.config.save();
        if let Some(stream) = &self.active {
            let ipc_path = stream.ipc_path.clone();
            self.rt.spawn(async move {
                let ipc = MpvIpc::new(ipc_path);
                let _ = ipc.set_volume(clamped).await;
            });
        }
    }

    fn set_video_zoom(&mut self, zoom: f64) {
        let clamped = (zoom.clamp(-0.5, 2.5) * 100.0).round() / 100.0;
        self.video_zoom = clamped;
        if let Some(stream) = &self.active {
            let ipc_path = stream.ipc_path.clone();
            self.rt.spawn(async move {
                let ipc = MpvIpc::new(ipc_path);
                let _ = ipc.set_video_zoom(clamped).await;
            });
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        if self.active.is_none() {
            return;
        }
        self.fullscreen = !self.fullscreen;
        self.last_fs_toggle = Some(Instant::now());
        self.last_video_press = None;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
    }

    /// Reliable double-click detection over the video viewport (handles Win32 `--wid` child HWND
    /// clicks even with slight mouse movement or 250ms idle repaint intervals).
    fn handle_video_double_click(
        &mut self,
        ctx: &egui::Context,
        video_rect: egui::Rect,
        resp: &egui::Response,
    ) {
        let now = Instant::now();
        if self
            .last_fs_toggle
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(300))
        {
            return;
        }

        let pointer_in_video = ctx
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|p| video_rect.contains(p));
        let primary_pressed = pointer_in_video && ctx.input(|i| i.pointer.primary_pressed());

        let manual_dbl = primary_pressed
            && self
                .last_video_press
                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(480));

        if resp.double_clicked() || manual_dbl {
            self.toggle_fullscreen(ctx);
        } else if primary_pressed {
            self.last_video_press = Some(now);
        }
    }

    fn trigger_refresh_previews(&mut self, ctx: &egui::Context) {
        let tracked = self.config.tracked_channels();
        if tracked.is_empty() {
            self.previews_inflight = 0;
            return;
        }
        self.previews_inflight = self.previews_inflight.saturating_add(tracked.len());
        self.last_previews_tick = Instant::now();

        for slug in tracked {
            let client = self.client.clone();
            let http = self.http_emotes.clone();
            let tx = self.event_tx.clone();
            let ctx_clone = ctx.clone();

            self.rt.spawn(async move {
                let payload = if let Ok(info) = client.resolve_channel(&slug).await {
                    let thumb = if info.is_live
                        && let Some(url) = info.thumbnail_url.clone()
                    {
                        if let Some(raw) = fetch_bytes_with_curl_fallback(&http, &url).await {
                            tokio::task::spawn_blocking(move || {
                                decode_preview_thumbnail(&raw, 244, 137)
                            })
                            .await
                            .ok()
                            .flatten()
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    Some((info, thumb))
                } else {
                    None
                };
                let _ = tx.send(AppEvent::PreviewLoaded(slug, payload));
                ctx_clone.request_repaint();
            });
        }
    }

    fn trigger_refresh_metadata(&mut self, ctx: &egui::Context) {
        let Some(stream) = &self.active else {
            return;
        };
        let slug = stream.info.slug.clone();
        let client = self.client.clone();
        let tx = self.event_tx.clone();
        let ctx_clone = ctx.clone();

        self.rt.spawn(async move {
            if let Ok(info) = client.resolve_channel(&slug).await {
                let _ = tx.send(AppEvent::MetadataRefreshed(info));
                ctx_clone.request_repaint();
            }
        });
    }

    fn start_oauth_login(&mut self, ctx: &egui::Context) {
        let client_id = self.config.kick_client_id.trim().to_string();
        let client_secret = self.config.kick_client_secret.trim().to_string();
        if client_id.is_empty() || client_secret.is_empty() || self.auth_in_progress {
            return;
        }
        self.auth_in_progress = true;
        self.auth_status = Some("Abriendo navegador para autorizar Kick OAuth...".into());

        let tx = self.event_tx.clone();
        let ctx_clone = ctx.clone();
        self.rt.spawn(async move {
            let res = run_oauth_login(&client_id, &client_secret)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::OAuthFinished(res));
            ctx_clone.request_repaint();
        });
    }

    fn current_chat_token(&self) -> Option<(usize, &str)> {
        last_whitespace_token(&self.chat_input)
    }

    fn apply_emote_completion(&mut self, ctx: &egui::Context, emote: &EmoteInfo) {
        let composer_id = egui::Id::new("chat_composer_input");
        if let Some((start, _)) = self.current_chat_token() {
            self.chat_input.truncate(start);
        } else if !self.chat_input.is_empty() && !self.chat_input.ends_with(' ') {
            self.chat_input.push(' ');
        }
        self.chat_input.push_str(&emote.insert_text);
        self.chat_input.push(' ');
        self.emote_ac_open = false;
        self.emote_ac_idx = 0;
        self.emote_ac_last_token.clear();

        // Move caret to end of text and keep focus on the chat composer
        let char_len = self.chat_input.chars().count();
        if let Some(mut state) = egui::TextEdit::load_state(ctx, composer_id) {
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(char_len),
                )));
            state.store(ctx, composer_id);
        }
        ctx.memory_mut(|m| m.request_focus(composer_id));
    }

    fn send_chat_message(&mut self, ctx: &egui::Context) {
        let raw_content = self.chat_input.trim().to_string();
        if raw_content.is_empty() || self.chat_sending {
            return;
        }
        let content = self.emote_set.expand_for_kick_send(&raw_content);
        self.emote_ac_open = false;
        self.emote_ac_idx = 0;
        let Some(stream) = &self.active else {
            return;
        };
        let Some(broadcaster_user_id) = stream.info.user_id else {
            self.chat_send_error = Some("No se encontró broadcaster_user_id.".into());
            return;
        };
        let Some(tokens) = self.config.oauth_tokens.clone() else {
            self.chat_send_error = Some("Conectá tu cuenta en [SYS] para chatear.".into());
            return;
        };

        self.chat_sending = true;
        self.chat_send_error = None;
        self.chat_input.clear();

        // Contract C1 (Instant Feedback): show optimistic local echo in < 16 ms
        let sender_name = tokens
            .username
            .clone()
            .unwrap_or_else(|| "vos".to_string());
        let local_id = self
            .chat_reconciler
            .push_optimistic(sender_name.clone(), content.clone());
        let optimistic_segs = parse_message_segments(&content, &self.emote_set);
        self.queue_emote_downloads(ctx, &optimistic_segs);
        if self.chat_messages.len() >= MAX_CHAT_MESSAGES {
            self.chat_messages.pop_front();
        }
        self.chat_messages.push_back(RenderedChatMessage {
            sender: sender_name,
            color: theme::SPECTRAL_GREEN,
            segments: optimistic_segs,
            pending: true,
        });

        let client_id = self.config.kick_client_id.clone();
        let client_secret = self.config.kick_client_secret.clone();
        let tx = self.event_tx.clone();
        let ctx_clone = ctx.clone();

        self.rt.spawn(async move {
            let res = async {
                let mut current = tokens;
                let mut updated: Option<OAuthTokens> = None;

                if current.is_expiring_soon()
                    && let Some(rt) = current.refresh_token.as_deref()
                {
                    let refreshed = refresh_access_token_fast(
                        &client_id,
                        &client_secret,
                        rt,
                        current.username.clone(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                    current = refreshed.clone();
                    updated = Some(refreshed);
                }

                match send_chat_message(&current.access_token, broadcaster_user_id, &content).await
                {
                    Ok(msg_id) => Ok((updated, msg_id)),
                    Err(OAuthError::Unauthorized) => {
                        let rt = current.refresh_token.as_deref().ok_or_else(|| {
                            "Sesión expirada. Volvé a iniciar sesión en [SYS].".to_string()
                        })?;
                        let refreshed = refresh_access_token_fast(
                            &client_id,
                            &client_secret,
                            rt,
                            current.username.clone(),
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                        let msg_id = send_chat_message(
                            &refreshed.access_token,
                            broadcaster_user_id,
                            &content,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                        Ok((Some(refreshed), msg_id))
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            .await;

            let _ = tx.send(AppEvent::ChatMessageSent {
                local_id,
                raw_input: raw_content,
                result: res,
            });
            ctx_clone.request_repaint();
        });
    }

    fn run_import_bulk(&mut self, ctx: &egui::Context) {
        let raw = self.import_bulk_input.trim().to_string();
        if raw.is_empty() {
            return;
        }
        let mut added = 0usize;
        for token in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
            let trimmed = token.trim().trim_start_matches('@');
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(slug) = normalize_slug(trimmed)
                && !slug.is_empty()
                && self.config.add_favorite(&slug)
            {
                added += 1;
            }
        }
        self.import_bulk_input.clear();
        self.import_status = Some(if added > 0 {
            format!("Se agregaron {added} canal(es) a FAVS.")
        } else {
            "Esos canales ya estaban en FAVS.".into()
        });
        if added > 0 {
            self.trigger_refresh_previews(ctx);
        }
    }

    fn run_import_followed(&mut self, ctx: &egui::Context) {
        let token = self.import_token_input.trim().to_string();
        if token.is_empty() || self.import_in_progress {
            return;
        }
        self.import_in_progress = true;
        self.import_status = Some("Consultando tus canales seguidos...".into());
        self.import_token_input.clear();

        let client = self.client.clone();
        let tx = self.event_tx.clone();
        let ctx_clone = ctx.clone();

        self.rt.spawn(async move {
            let res = client
                .fetch_followed_channels(&token)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::FollowedImported(res));
            ctx_clone.request_repaint();
        });
    }

    fn process_events(&mut self, ctx: &egui::Context) {
        // 1. Drain async app events
        while let Ok(ev) = self.event_rx.try_recv() {
            match ev {
                AppEvent::StreamLoaded(result) => {
                    self.loading = false;
                    self.loading_target = None;
                    match result {
                        Ok((stream, emote_set)) => {
                            self.ram_monitor.set_player_pid(stream.pid);
                            self.ram_snapshot = self.ram_monitor.sample();
                            self.config.record_recent(&stream.info.slug);
                            self.emote_set = emote_set;
                            self.emote_failed.clear();
                            self.emote_picker_open = false;
                            self.chat_messages.clear();
                            self.chat_reconciler.clear();

                            let channel_id = stream.info.channel_id;
                            let chatroom_id = stream.info.chatroom_id;

                            self.status_message = None;
                            self.error_message = None;
                            self.paused = false;
                            self.muted = false;
                            self.video_zoom = 0.0;
                            self.last_metadata_tick = Instant::now();
                            self.active = Some(stream);

                            if let Some(chatroom_id) = chatroom_id {
                                self.connect_chat(ctx, channel_id, chatroom_id);
                            } else {
                                self.disconnect_chat();
                                self.chat_status = "Chat no disponible".into();
                            }
                        }
                        Err(err) => {
                            self.ram_monitor.set_player_pid(None);
                            self.set_video_visible(false);
                            self.active = None;
                            self.status_message = None;
                            self.chat_status = "Sin chat".into();
                            self.error_message = Some(err);
                        }
                    }
                }
                AppEvent::PlaybackStopped => {
                    self.ram_monitor.set_player_pid(None);
                    self.ram_snapshot = self.ram_monitor.sample();
                }
                AppEvent::PlayerExited(exited_pid) => {
                    // Ignore stale watchdog events from an old player after switching channels
                    let matches_active = self
                        .active
                        .as_ref()
                        .is_some_and(|a| a.pid == exited_pid);
                    if !self.loading && matches_active {
                        self.active = None;
                        self.paused = false;
                        self.muted = false;
                        self.set_video_visible(false);
                        if self.fullscreen {
                            self.fullscreen = false;
                            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                        }
                        self.reset_chat_state();
                        self.ram_monitor.set_player_pid(None);
                        self.status_message = Some("El reproductor se cerró.".into());
                    }
                }
                AppEvent::MetadataRefreshed(info) => {
                    if let Some(active) = &mut self.active
                        && active.info.slug == info.slug
                    {
                        active.info.title = info.title;
                        active.info.category = info.category;
                        active.info.viewers = info.viewers;
                        active.info.is_live = info.is_live;
                        if info.started_at_unix.is_some() {
                            active.info.started_at_unix = info.started_at_unix;
                        }
                    }
                }
                AppEvent::PreviewLoaded(slug, payload) => {
                    self.previews_inflight = self.previews_inflight.saturating_sub(1);
                    if let Some((info, img)) = payload {
                        let thumbnail = img.map(|ci| {
                            ctx.load_texture(format!("prev_{slug}"), ci, TextureOptions::LINEAR)
                        });
                        self.channel_previews
                            .insert(slug, ChannelPreview { info, thumbnail });
                    }
                }
                AppEvent::EmoteFetched(key, maybe_decoded) => {
                    self.emote_inflight.remove(&key);
                    if let Some(decoded) = maybe_decoded {
                        self.emote_failed.remove(&key);
                        let uploaded = UploadedEmote::upload(ctx, &key, decoded);
                        if uploaded.is_animated() {
                            self.has_animated_emotes = true;
                        }
                        if self.emote_cache.len() >= MAX_CACHED_EMOTES
                            && let Some(oldest) = self.emote_order.pop_front()
                        {
                            self.emote_cache.remove(&oldest);
                        }
                        self.emote_order.push_back(key.clone());
                        self.emote_cache.insert(key, uploaded);
                    } else {
                        if self.emote_failed.len() >= 256 {
                            self.emote_failed.clear();
                        }
                        self.emote_failed.insert(key, Instant::now());
                    }
                }
                AppEvent::OAuthFinished(res) => {
                    self.auth_in_progress = false;
                    match res {
                        Ok(tokens) => {
                            let label = tokens.username.as_deref().unwrap_or("usuario").to_string();
                            self.config.oauth_tokens = Some(tokens);
                            self.config.save();
                            self.oauth_setup_open = false;
                            self.auth_status = Some(format!("Conectado como @{label}"));
                        }
                        Err(e) => {
                            self.auth_status = Some(format!("Error: {e}"));
                        }
                    }
                }
                AppEvent::ChatMessageSent {
                    local_id,
                    raw_input,
                    result,
                } => {
                    self.chat_sending = false;
                    match result {
                        Ok((maybe_new_tokens, server_msg_id)) => {
                            if let Some(t) = maybe_new_tokens {
                                self.config.oauth_tokens = Some(t);
                                self.config.save();
                            }
                            if let Some(idx) =
                                self.chat_reconciler.confirm_optimistic(local_id, server_msg_id)
                                && let Some(rendered) = self.chat_messages.get_mut(idx)
                            {
                                rendered.pending = false;
                            }
                            self.chat_send_error = None;
                        }
                        Err(e) => {
                            if let Some(idx) = self.chat_reconciler.rollback_optimistic(local_id)
                                && idx < self.chat_messages.len()
                            {
                                self.chat_messages.remove(idx);
                            }
                            // Restore the exact raw user text (never expanded `[emote:ID:Name]`)
                            self.chat_input = raw_input;
                            self.chat_send_error = Some(e);
                        }
                    }
                }
                AppEvent::FollowedImported(res) => {
                    self.import_in_progress = false;
                    match res {
                        Ok(slugs) => {
                            let mut added = 0usize;
                            for slug in slugs {
                                if self.config.add_favorite(&slug) {
                                    added += 1;
                                }
                            }
                            self.import_status = Some(if added > 0 {
                                format!("Importados {added} canales a FAVS.")
                            } else {
                                "Todos tus seguidos ya estaban en FAVS.".into()
                            });
                            if added > 0 {
                                self.trigger_refresh_previews(ctx);
                            }
                        }
                        Err(e) => {
                            self.import_status = Some(format!("Error: {e}"));
                        }
                    }
                }
            }
        }

        // 2. Drain live chat events
        let mut drained = Vec::new();
        if let Some(rx) = &mut self.chat_rx {
            for _ in 0..40 {
                match rx.try_recv() {
                    Ok(ev) => drained.push(ev),
                    Err(_) => break,
                }
            }
        }
        for ev in drained {
            match ev {
                ChatEvent::Connected => {
                    self.chat_connected = true;
                    self.chat_status = "EN VIVO".into();
                }
                ChatEvent::Disconnected(reason) => {
                    self.chat_connected = false;
                    self.chat_status = reason;
                }
                ChatEvent::Message(msg) => {
                    self.push_chat_message(ctx, msg);
                }
            }
        }

        // 3. Periodic timers
        let now = Instant::now();
        if now.duration_since(self.last_ram_tick) >= Duration::from_millis(2500) {
            self.last_ram_tick = now;
            self.ram_snapshot = self.ram_monitor.sample();
            if !self.loading
                && let Some(active) = &self.active
            {
                let expected_pid = active.pid;
                let handle = Arc::clone(&self.player_handle);
                let tx = self.event_tx.clone();
                let ctx_clone = ctx.clone();
                self.rt.spawn(async move {
                    let mut guard = handle.lock().await;
                    let dead = match guard.as_mut() {
                        Some(mpv) => mpv.pid() == expected_pid && !mpv.is_running(),
                        None => true,
                    };
                    if dead {
                        *guard = None;
                        let _ = tx.send(AppEvent::PlayerExited(expected_pid));
                        ctx_clone.request_repaint();
                    }
                });
            }
        }

        if self.active.is_some()
            && now.duration_since(self.last_metadata_tick) >= Duration::from_secs(300)
        {
            self.last_metadata_tick = now;
            self.trigger_refresh_metadata(ctx);
        }

        if now.duration_since(self.last_previews_tick) >= Duration::from_secs(600) {
            self.last_previews_tick = now;
            self.trigger_refresh_previews(ctx);
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(Key::F11)) {
            self.toggle_fullscreen(ctx);
        }
        if self.fullscreen && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.fullscreen = false;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
        if self.active.is_some()
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::Num0))
        {
            self.set_video_zoom(0.0);
        }
    }
}

impl eframe::App for KickApp {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.set_video_visible(false);
        self.disconnect_chat();
        let handle = Arc::clone(&self.player_handle);
        self.rt.block_on(async move {
            if let Some(mut mpv) = handle.lock().await.take() {
                mpv.stop().await;
            }
        });
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_events(ctx);
        self.handle_shortcuts(ctx);

        let screen = ctx.screen_rect();
        let win_w = screen.width();
        let win_h = screen.height();

        let is_mini = !self.fullscreen && self.active.is_some() && (win_w < 680.0 || win_h < 420.0);
        let show_top = !self.fullscreen && !is_mini;
        let show_sidebar = !self.fullscreen
            && !is_mini
            && self.sidebar_open
            && !(self.active.is_some() && win_w < 860.0);
        let sidebar_w = if win_w < 1160.0 { 300.0 } else { 350.0 };

        // --- 1. TOP BAR ---
        if show_top {
            egui::TopBottomPanel::top("top_bar")
                .exact_height(TOP_BAR_HEIGHT)
                .frame(
                    Frame::new()
                        .fill(theme::BG_PANEL)
                        .stroke(Stroke::new(1.0_f32, theme::BORDER_HAIRLINE))
                        .inner_margin(Margin::symmetric(12, 8)),
                )
                .show(ctx, |ui| {
                    self.ui_top_bar(ui, ctx, win_w);
                });
        }

        // --- 2. RIGHT SIDEBAR ---
        if show_sidebar {
            egui::SidePanel::right("right_sidebar")
                .exact_width(sidebar_w)
                .resizable(false)
                .frame(
                    Frame::new()
                        .fill(theme::BG_PANEL)
                        .stroke(Stroke::new(1.0_f32, theme::BORDER_HAIRLINE))
                        .inner_margin(Margin::same(10)),
                )
                .show(ctx, |ui| {
                    self.ui_sidebar(ui, ctx);
                });
        }

        // --- 3. CENTRAL STAGE (Video / Audio Scope / Loading / Home Dashboard) ---
        egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::BG_VOID).inner_margin(Margin::ZERO))
            .show(ctx, |ui| {
                self.ui_main_stage(ui, ctx, is_mini);
            });

        // --- 4. SMART GPU REPAINT SCHEDULING ---
        let scope_visible = self.loading
            || self.active.is_none()
            || self.active.as_ref().is_some_and(|a| a.audio_only);
        if scope_visible && !self.fullscreen {
            // Smooth 60 FPS GPU oscilloscope (< 1% CPU on OpenGL)
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.has_animated_emotes && show_sidebar && self.sidebar_tab == SidebarTab::Chat {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}

// ============================================================================
// UI SECTIONS
// ============================================================================

impl KickApp {
    fn ui_top_bar(&mut self, ui: &mut Ui, ctx: &egui::Context, win_w: f32) {
        let compact = win_w < 1040.0;
        let narrow = win_w < 580.0;

        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            // Status LED + Brand
            let led_col = if self.active.is_some() {
                theme::SPECTRAL_GREEN
            } else if self.loading {
                theme::SPECTRAL_YELLOW
            } else {
                theme::SPECTRAL_CYAN
            };
            theme::draw_led(ui, led_col, 7.0);
            ui.label(theme::mono_bold("KICK", 15.0, theme::SPECTRAL_GREEN));
            if !narrow {
                ui.label(theme::mono("//", 13.0, theme::TEXT_DISABLED));
                ui.label(theme::mono_bold("LITE", 15.0, theme::TEXT_PRIMARY));
            }

            ui.add_space(4.0);

            // Search Input
            let input_w = if narrow {
                120.0
            } else if compact {
                190.0
            } else {
                250.0
            };
            let resp = ui.add_sized(
                [input_w, 26.0],
                TextEdit::singleline(&mut self.channel_input)
                    .vertical_align(Align::Center)
                    .margin(Margin::symmetric(8, 5))
                    .hint_text("BUSCAR CANAL DE KICK...")
                    .font(egui::FontId::monospace(12.0)),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let target = self.channel_input.clone();
                self.launch_channel(ctx, target);
            }

            let can_launch = !self.loading && !self.channel_input.trim().is_empty();
            if theme::primary_button(ui, if self.loading { "..." } else { "VER" }, can_launch)
                .clicked()
            {
                let target = self.channel_input.clone();
                self.launch_channel(ctx, target);
            }

            if !narrow
                && theme::hud_button(ui, "+ FAV", false).clicked()
                && let Ok(slug) = normalize_slug(&self.channel_input)
                && !slug.is_empty()
                && self.config.add_favorite(&slug)
            {
                self.trigger_refresh_previews(ctx);
            }

            // Right-aligned telemetry + sidebar toggle
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                if theme::hud_button(
                    ui,
                    if self.sidebar_open { "TEATRO" } else { "CHAT" },
                    !self.sidebar_open,
                )
                .clicked()
                {
                    self.sidebar_open = !self.sidebar_open;
                }

                if !narrow {
                    let app_m = self.ram_snapshot.app_mb.round() as u64;
                    let mpv_m = self.ram_snapshot.player_mb.round() as u64;
                    let tot_m = self.ram_snapshot.total_mb.round() as u64;
                    theme::telemetry_box().show(ui, |ui| {
                        ui.label(theme::mono(
                            format!("MEM {app_m:03}+{mpv_m:03}={tot_m:03}M"),
                            11.0,
                            theme::TEXT_SECONDARY,
                        ));
                    });
                }

                if !compact {
                    let elapsed = self.anim_start.elapsed().as_millis() as u64;
                    let tick = (elapsed / 420) as u32;
                    let b0 = ((tick.wrapping_mul(37).wrapping_add(0x2A)) & 0xFF) as u8;
                    let b1 = ((tick.wrapping_mul(73).wrapping_add(0x9C)) & 0xFF) as u8;
                    let b2 = ((tick.wrapping_mul(19).wrapping_add(0xE1)) & 0xFF) as u8;
                    let b3 = ((tick.wrapping_mul(53).wrapping_add(0x54)) & 0xFF) as u8;
                    let accent = match tick % 4 {
                        0 => theme::SPECTRAL_CYAN,
                        1 => theme::SPECTRAL_GREEN,
                        2 => theme::SPECTRAL_MAGENTA,
                        _ => theme::SPECTRAL_YELLOW,
                    };
                    theme::telemetry_box().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.label(theme::mono(format!("{b0:02X}"), 10.0, theme::TEXT_MUTED));
                            ui.label(theme::mono(format!("{b1:02X}"), 10.0, theme::TEXT_MUTED));
                            ui.label(theme::mono_bold(format!("{b2:02X}"), 10.0, accent));
                            ui.label(theme::mono(format!("{b3:02X}"), 10.0, theme::TEXT_MUTED));
                        });
                    });
                }
            });
        });
    }

    fn ui_main_stage(&mut self, ui: &mut Ui, ctx: &egui::Context, is_mini: bool) {
        let elapsed_s = self.anim_start.elapsed().as_secs_f32();

        // --- A. LOADING STATE ---
        if self.loading {
            self.set_video_visible(false);
            self.ui_scope_banner(
                ui,
                elapsed_s,
                true,
                "SYNC // CONECTANDO...",
                self.loading_target
                    .as_deref()
                    .unwrap_or("KICK")
                    .to_uppercase()
                    .as_str(),
            );
            ui.centered_and_justified(|ui| {
                theme::module_card()
                    .inner_margin(Margin::same(20))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(theme::mono_bold(
                                "SINCRONIZANDO SEÑAL...",
                                14.0,
                                theme::SPECTRAL_CYAN,
                            ));
                            ui.add_space(6.0);
                            ui.label(theme::mono(
                                self.status_message.as_deref().unwrap_or("Conectando..."),
                                12.0,
                                theme::TEXT_SECONDARY,
                            ));
                        });
                    });
            });
            return;
        }

        // --- B. ACTIVE STREAM ---
        if self.active.is_some() {
            let bottom_h = if self.fullscreen {
                0.0
            } else if is_mini {
                MINI_BAR_HEIGHT
            } else {
                BOTTOM_BAR_HEIGHT
            };
            let full_rect = ui.available_rect_before_wrap();
            let video_h = (full_rect.height() - bottom_h).max(1.0);
            let video_rect = egui::Rect::from_min_size(
                full_rect.min,
                egui::vec2(full_rect.width(), video_h),
            );

            let audio_only = self.active.as_ref().is_some_and(|a| a.audio_only);

            if audio_only {
                self.set_video_visible(false);
                let resp = ui.allocate_rect(video_rect, Sense::click());
                telemetry::draw_scope(ui, video_rect, elapsed_s, !self.paused);
                self.handle_video_double_click(ctx, video_rect, &resp);
                // Center Audio-Only overlay card
                let card_w = 340.0_f32.min(video_rect.width() - 32.0);
                let card_rect = egui::Rect::from_center_size(
                    video_rect.center(),
                    egui::vec2(card_w, 90.0),
                );
                let stream_name = self
                    .active
                    .as_ref()
                    .map(|a| a.info.username.to_uppercase())
                    .unwrap_or_default();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(card_rect));
                theme::module_card().show(&mut child, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(theme::mono_bold(
                            "MODO SOLO AUDIO // ULTRA-LOW RAM",
                            11.0,
                            theme::SPECTRAL_CYAN,
                        ));
                        ui.add_space(4.0);
                        ui.label(theme::mono_bold(&stream_name, 16.0, theme::TEXT_PRIMARY));
                        ui.label(theme::mono(
                            if self.paused { "PAUSADO" } else { "REPRODUCIENDO" },
                            11.0,
                            theme::SPECTRAL_GREEN,
                        ));
                    });
                });
            } else {
                // Hardware D3D11 mpv child HWND
                let resp = ui.allocate_rect(video_rect, Sense::click());
                ui.painter().rect_filled(video_rect, 0.0, theme::BG_VOID);
                self.sync_video_rect(ctx, video_rect);
                self.handle_video_double_click(ctx, video_rect, &resp);

                // Mouse wheel over video: volume (±5% per discrete notch) or Ctrl+zoom
                if resp.hovered() || self.fullscreen {
                    let (scroll_y, ctrl) =
                        ctx.input(|i| (i.raw_scroll_delta.y, i.modifiers.ctrl));
                    if scroll_y.abs() > 0.1 {
                        let dir = if scroll_y > 0.0 { 1.0 } else { -1.0 };
                        if ctrl {
                            self.set_video_zoom(self.video_zoom + dir * 0.1);
                        } else {
                            self.set_volume(self.volume + dir * 5.0);
                        }
                    }
                }
            }

            // Bottom Control Bar
            if !self.fullscreen {
                let bar_rect = egui::Rect::from_min_size(
                    egui::pos2(full_rect.left(), full_rect.top() + video_h),
                    egui::vec2(full_rect.width(), bottom_h),
                );
                let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar_rect));
                Frame::new()
                    .fill(theme::BG_PANEL)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_HAIRLINE))
                    .inner_margin(Margin::symmetric(12, if is_mini { 6 } else { 8 }))
                    .show(&mut bar_ui, |ui| {
                        ui.set_min_size(ui.available_size());
                        if is_mini {
                            self.ui_mini_bar(ui, ctx);
                        } else {
                            self.ui_bottom_bar(ui, ctx);
                        }
                    });
            }
            return;
        }

        // --- C. IDLE HOME DASHBOARD ---
        self.set_video_visible(false);
        self.ui_home_dashboard(ui, ctx, elapsed_s);
    }

    fn ui_scope_banner(
        &self,
        ui: &mut Ui,
        elapsed_s: f32,
        audio_active: bool,
        title: &str,
        subtitle: &str,
    ) {
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 112.0), Sense::hover());
        telemetry::draw_scope(ui, rect, elapsed_s, audio_active);

        let painter = ui.painter_at(rect);
        let frame_num = ((elapsed_s * 60.0) as u64) % 999;

        // Top-left & top-right micro HUD labels
        painter.text(
            egui::pos2(rect.left() + 14.0, rect.top() + 14.0),
            egui::Align2::LEFT_TOP,
            "W = LOG(Z - P(T)) - LOG(Z + P(T))",
            egui::FontId::monospace(10.0),
            theme::TEXT_MUTED,
        );
        painter.text(
            egui::pos2(rect.right() - 14.0, rect.top() + 14.0),
            egui::Align2::RIGHT_TOP,
            format!("F{frame_num:03}/999  OBSIDIAN HUD"),
            egui::FontId::monospace(10.0),
            theme::TEXT_MUTED,
        );

        // Center title + subtitle
        painter.text(
            egui::pos2(rect.center().x, rect.center().y - 6.0),
            egui::Align2::CENTER_CENTER,
            title,
            egui::FontId::monospace(19.0),
            theme::TEXT_PRIMARY,
        );
        painter.text(
            egui::pos2(rect.center().x, rect.center().y + 16.0),
            egui::Align2::CENTER_CENTER,
            subtitle,
            egui::FontId::monospace(11.0),
            theme::SPECTRAL_CYAN,
        );

        // Hairline bottom divider
        painter.line_segment(
            [
                egui::pos2(rect.left(), rect.bottom()),
                egui::pos2(rect.right(), rect.bottom()),
            ],
            Stroke::new(1.0_f32, theme::BORDER_HAIRLINE),
        );
    }

    fn ui_home_dashboard(&mut self, ui: &mut Ui, ctx: &egui::Context, elapsed_s: f32) {
        self.ui_scope_banner(
            ui,
            elapsed_s,
            false,
            "KICK // LITE",
            "ULTRA-LOW RAM STREAM RECEIVER  •  OPENGL GPU",
        );

        let mut launch_target: Option<String> = None;

        ScrollArea::vertical()
            .id_salt("home_dashboard_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(16, 14))
                    .show(ui, |ui| {
                        // Error banner if any (with dismiss button)
                        let mut dismiss_error = false;
                        if let Some(err) = self.error_message.clone() {
                            Frame::new()
                                .fill(Color32::from_rgb(0x1E, 0x0A, 0x0A))
                                .stroke(Stroke::new(1.0_f32, theme::SPECTRAL_RED))
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(theme::mono(
                                            format!("AVISO // {err}"),
                                            12.0,
                                            theme::SPECTRAL_RED,
                                        ));
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if theme::danger_button(ui, "X").clicked() {
                                                    dismiss_error = true;
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(10.0);
                        }
                        if dismiss_error {
                            self.error_message = None;
                        }

                        // Collect live vs offline channels
                        let tracked = self.config.tracked_channels();
                        let mut live_slugs: Vec<String> = tracked
                            .iter()
                            .filter(|s| {
                                self.channel_previews
                                    .get(*s)
                                    .is_some_and(|p| p.info.is_live)
                            })
                            .cloned()
                            .collect();
                        live_slugs.sort_by(|a, b| {
                            let va = self
                                .channel_previews
                                .get(a)
                                .and_then(|p| p.info.viewers)
                                .unwrap_or(0);
                            let vb = self
                                .channel_previews
                                .get(b)
                                .and_then(|p| p.info.viewers)
                                .unwrap_or(0);
                            vb.cmp(&va).then_with(|| a.cmp(b))
                        });

                        let offline_slugs: Vec<String> = tracked
                            .iter()
                            .filter(|s| {
                                !self
                                    .channel_previews
                                    .get(*s)
                                    .is_some_and(|p| p.info.is_live)
                            })
                            .cloned()
                            .collect();

                        // Header row: EN VIVO AHORA (N) + ACTUALIZAR
                        ui.horizontal(|ui| {
                            theme::draw_led(ui, theme::SPECTRAL_GREEN, 6.0);
                            ui.label(theme::mono_bold(
                                format!("EN VIVO AHORA ({})", live_slugs.len()),
                                12.0,
                                theme::TEXT_PRIMARY,
                            ));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let label = if self.previews_inflight > 0 {
                                    "ACTUALIZANDO..."
                                } else {
                                    "ACTUALIZAR"
                                };
                                if theme::hud_button(ui, label, false).clicked() {
                                    self.trigger_refresh_previews(ctx);
                                }
                            });
                        });

                        ui.add_space(10.0);

                        if live_slugs.is_empty() {
                            theme::module_card().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(theme::mono(
                                    if tracked.is_empty() {
                                        "Agregá canales a FAVS o buscá uno arriba para ver previews en vivo acá."
                                    } else if self.previews_inflight > 0 {
                                        "Consultando canales en vivo..."
                                    } else {
                                        "Ninguno de tus canales favoritos está en vivo ahora."
                                    },
                                    12.0,
                                    theme::TEXT_MUTED,
                                ));
                            });
                        } else {
                            let avail_w = ui.available_width();
                            let card_w = 248.0_f32;
                            let gap = 12.0_f32;
                            let cols = ((avail_w + gap) / (card_w + gap)).floor().max(1.0) as usize;

                            for row_slugs in live_slugs.chunks(cols) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for slug in row_slugs {
                                        if let Some(prev) = self.channel_previews.get(slug)
                                            && self.ui_live_card(ui, card_w, prev)
                                        {
                                            launch_target = Some(slug.clone());
                                        }
                                    }
                                });
                                ui.add_space(gap);
                            }
                        }

                        // Offline / Recent quick pills
                        if !offline_slugs.is_empty() {
                            ui.add_space(12.0);
                            ui.separator();
                            ui.add_space(8.0);
                            ui.label(theme::mono_bold(
                                "OFFLINE / RECIENTES",
                                11.0,
                                theme::TEXT_MUTED,
                            ));
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                                for slug in &offline_slugs {
                                    if theme::hud_button(ui, &slug.to_uppercase(), false).clicked()
                                    {
                                        launch_target = Some(slug.clone());
                                    }
                                }
                            });
                        }
                    });
            });

        if let Some(slug) = launch_target {
            self.launch_channel(ctx, slug);
        }
    }

    fn ui_live_card(&self, ui: &mut Ui, card_w: f32, prev: &ChannelPreview) -> bool {
        let mut clicked = false;
        let thumb_w = card_w - 2.0;
        let thumb_h = (thumb_w * 9.0 / 16.0).round();

        let resp = Frame::new()
            .fill(theme::BG_CARD)
            .stroke(Stroke::new(1.0_f32, theme::BORDER_HAIRLINE))
            .inner_margin(Margin::ZERO)
            .show(ui, |ui| {
                ui.set_width(card_w);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;

                    // Thumbnail
                    if let Some(tex) = &prev.thumbnail {
                        ui.add(
                            Image::from_texture((tex.id(), Vec2::new(thumb_w, thumb_h)))
                                .sense(Sense::click()),
                        );
                    } else {
                        let (r, _) = ui.allocate_exact_size(
                            Vec2::new(thumb_w, thumb_h),
                            Sense::click(),
                        );
                        ui.painter().rect_filled(r, 0.0, theme::BG_VOID);
                        ui.painter().text(
                            r.center(),
                            egui::Align2::CENTER_CENTER,
                            "LIVE PREVIEW",
                            egui::FontId::monospace(10.0),
                            theme::TEXT_MUTED,
                        );
                    }

                    // Meta footer
                    Frame::new().inner_margin(Margin::same(8)).show(ui, |ui| {
                        ui.set_width(card_w - 16.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            ui.horizontal(|ui| {
                                theme::signal_badge(ui, "LIVE", theme::SPECTRAL_RED);
                                ui.label(theme::mono_bold(
                                    truncate_chars(&prev.info.username.to_uppercase(), 14),
                                    12.0,
                                    theme::TEXT_PRIMARY,
                                ));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if let Some(v) = prev.info.viewers {
                                        ui.label(theme::mono_bold(
                                            format!("{v}"),
                                            11.0,
                                            theme::SPECTRAL_CYAN,
                                        ));
                                    }
                                });
                            });

                            if let Some(title) = &prev.info.title {
                                ui.label(
                                    RichText::new(truncate_chars(title, 34))
                                        .size(11.0)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            }

                            if let Some(cat) = &prev.info.category {
                                ui.label(theme::mono(
                                    truncate_chars(&cat.to_uppercase(), 28),
                                    10.0,
                                    theme::SPECTRAL_GREEN,
                                ));
                            }
                        });
                    });
                });
            })
            .response;

        let click_resp = ui.interact(
            resp.rect,
            ui.id().with(("live_card", &prev.info.slug)),
            Sense::click(),
        );
        if click_resp.hovered() {
            ui.painter().rect_stroke(
                resp.rect,
                CornerRadius::ZERO,
                Stroke::new(1.0_f32, theme::SPECTRAL_CYAN),
                egui::StrokeKind::Inside,
            );
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if click_resp.clicked() {
            clicked = true;
        }
        clicked
    }

    fn ui_mini_bar(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let Some(stream) = self.active.clone() else {
            return;
        };
        let avail_w = ui.available_width();

        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;

            if theme::danger_button(ui, "LIVE").clicked() {
                self.sync_live_edge();
            }

            if avail_w > 460.0 {
                ui.label(theme::mono_bold(
                    truncate_chars(&stream.info.username.to_uppercase(), 12),
                    11.0,
                    theme::TEXT_PRIMARY,
                ));
            }

            if theme::hud_button(ui, if self.paused { "PLAY" } else { "PAUSA" }, self.paused)
                .clicked()
            {
                self.toggle_pause();
            }

            if theme::hud_button(ui, if self.muted { "UNMUTE" } else { "MUTE" }, self.muted)
                .clicked()
            {
                self.toggle_mute();
            }

            let mut vol = self.volume;
            let slider_w = if avail_w > 520.0 { 78.0 } else { 54.0 };
            if theme::hud_slider(ui, &mut vol, slider_w) {
                self.set_volume(vol);
            }
            ui.label(theme::mono(
                format!("{}%", self.volume.round() as i32),
                10.0,
                theme::TEXT_MUTED,
            ));

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if theme::danger_button(ui, "STOP").clicked() {
                    self.stop_playback(ctx);
                }
                if theme::hud_button(ui, "FULL", false).clicked() {
                    self.toggle_fullscreen(ctx);
                }
            });
        });
    }

    fn ui_bottom_bar(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let Some(stream) = self.active.clone() else {
            return;
        };
        let avail_w = ui.available_width();

        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;

            // Row 1: LIVE resync + Streamer + Title + Category + Uptime + Viewers
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                if theme::danger_button(ui, "• LIVE")
                    .on_hover_text("Click para resincronizar al borde en vivo")
                    .clicked()
                {
                    self.sync_live_edge();
                }

                ui.label(theme::mono_bold(
                    stream.info.username.to_uppercase(),
                    13.0,
                    theme::TEXT_PRIMARY,
                ));

                if avail_w > 560.0
                    && let Some(title) = &stream.info.title
                {
                    let max_chars = ((avail_w - 460.0) / 8.0).clamp(16.0, 56.0) as usize;
                    ui.label(theme::mono("//", 11.0, theme::TEXT_DISABLED));
                    ui.label(
                        RichText::new(truncate_chars(title, max_chars))
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                    );
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if let Some(viewers) = stream.info.viewers {
                        theme::telemetry_box().show(ui, |ui| {
                            ui.label(theme::mono(
                                format!("{viewers} VIEWERS"),
                                10.0,
                                theme::TEXT_SECONDARY,
                            ));
                        });
                    }
                    if avail_w > 640.0
                        && let Some(started) = stream.info.started_at_unix
                    {
                        theme::telemetry_box().show(ui, |ui| {
                            ui.label(theme::mono(
                                format!("UP {}", format_uptime(started)),
                                10.0,
                                theme::SPECTRAL_CYAN,
                            ));
                        });
                    }
                    if avail_w > 780.0
                        && let Some(cat) = &stream.info.category
                    {
                        ui.label(theme::mono_bold(
                            truncate_chars(&cat.to_uppercase(), 20),
                            10.0,
                            theme::SPECTRAL_GREEN,
                        ));
                    }
                });
            });

            // Row 2: Transport + Volume + Quality Pills + FULL + STOP
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                if theme::hud_button(ui, if self.paused { "PLAY" } else { "PAUSA" }, self.paused)
                    .clicked()
                {
                    self.toggle_pause();
                }

                if theme::hud_button(ui, if self.muted { "UNMUTE" } else { "MUTE" }, self.muted)
                    .clicked()
                {
                    self.toggle_mute();
                }

                let mut vol = self.volume;
                let slider_w = if avail_w > 760.0 { 104.0 } else { 74.0 };
                if theme::hud_slider(ui, &mut vol, slider_w) {
                    self.set_volume(vol);
                }
                ui.label(theme::mono(
                    format!("{}%", self.volume.round() as i32),
                    11.0,
                    theme::TEXT_SECONDARY,
                ));

                if self.video_zoom.abs() > 0.01
                    && theme::hud_button(ui, &format!("ZOOM {:+.1}", self.video_zoom), true)
                        .on_hover_text("Click o Ctrl+0 para resetear zoom")
                        .clicked()
                {
                    self.set_video_zoom(0.0);
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    if theme::danger_button(ui, "STOP").clicked() {
                        self.stop_playback(ctx);
                    }

                    if theme::hud_button(ui, "FULL", false).clicked() {
                        self.toggle_fullscreen(ctx);
                    }

                    // Quality selectors
                    if !stream.qualities.is_empty() {
                        if avail_w < 760.0 {
                            let cur = &stream.qualities[stream.selected_quality_idx];
                            if theme::hud_button(ui, &cur.label, true)
                                .on_hover_text("Click para ciclar calidad")
                                .clicked()
                            {
                                let next =
                                    (stream.selected_quality_idx + 1) % stream.qualities.len();
                                self.switch_quality(next);
                            }
                        } else {
                            // Render in reverse because of right_to_left layout
                            for (idx, q) in stream.qualities.iter().enumerate().rev() {
                                let selected = idx == stream.selected_quality_idx;
                                if theme::hud_button(ui, &q.label, selected).clicked() && !selected
                                {
                                    self.switch_quality(idx);
                                }
                            }
                        }
                    }
                });
            });
        });
    }

    fn ui_sidebar(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // Tab bar: CHAT | FAVS (N) | SYS
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if theme::hud_button(ui, "CHAT", self.sidebar_tab == SidebarTab::Chat).clicked() {
                self.sidebar_tab = SidebarTab::Chat;
            }
            let fav_label = format!("FAVS ({})", self.config.favorites.len());
            if theme::hud_button(ui, &fav_label, self.sidebar_tab == SidebarTab::Favorites)
                .clicked()
            {
                self.sidebar_tab = SidebarTab::Favorites;
            }
            if theme::hud_button(ui, "SYS", self.sidebar_tab == SidebarTab::Settings).clicked() {
                self.sidebar_tab = SidebarTab::Settings;
            }
        });

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        match self.sidebar_tab {
            SidebarTab::Chat => self.ui_chat_tab(ui, ctx),
            SidebarTab::Favorites => self.ui_favs_tab(ui, ctx),
            SidebarTab::Settings => self.ui_sys_tab(ui, ctx),
        }
    }

    fn ui_chat_tab(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let elapsed_ms = self.anim_start.elapsed().as_millis() as u64;

        // Top Chat Header: 7TV count + connection status (clickable to reconnect)
        ui.horizontal(|ui| {
            theme::signal_badge(
                ui,
                &format!("7TV // {:04}", self.emote_set.len()),
                theme::SPECTRAL_CYAN,
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let status_col = if self.chat_connected {
                    theme::SPECTRAL_GREEN
                } else if self.active.is_some() {
                    theme::SPECTRAL_YELLOW
                } else {
                    theme::TEXT_MUTED
                };
                let resp = ui
                    .scope(|ui| {
                        let w = &mut ui.visuals_mut().widgets;
                        w.inactive.weak_bg_fill = theme::BG_VOID;
                        w.inactive.bg_fill = theme::BG_VOID;
                        w.inactive.bg_stroke = Stroke::new(1.0_f32, theme::BORDER_HAIRLINE);
                        w.hovered.weak_bg_fill = theme::BG_CONTROL_HOVER;
                        w.hovered.bg_fill = theme::BG_CONTROL_HOVER;
                        w.hovered.bg_stroke = Stroke::new(1.0_f32, status_col);
                        w.hovered.expansion = 0.0;
                        ui.add(
                            Button::new(theme::mono_bold(
                                format!("• {}", self.chat_status.to_uppercase()),
                                10.0,
                                status_col,
                            ))
                            .corner_radius(CornerRadius::ZERO),
                        )
                    })
                    .inner
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.on_hover_text("Click para reconectar chat").clicked()
                    && let Some(stream) = &self.active
                    && let Some(chatroom_id) = stream.info.chatroom_id
                {
                    let channel_id = stream.info.channel_id;
                    self.connect_chat(ctx, channel_id, chatroom_id);
                }
            });
        });

        ui.add_space(6.0);

        // Pre-parse live emote preview segments while typing (without shifting any widget IDs)
        let preview_segs = if !self.chat_input.is_empty() {
            let segs = parse_message_segments(&self.chat_input, &self.emote_set);
            let has_em = segs
                .iter()
                .any(|s| matches!(s, ChatSegment::Emote { .. }));
            if has_em {
                self.queue_emote_downloads(ctx, &segs);
                Some(segs)
            } else {
                None
            }
        } else {
            None
        };

        // 1. PINNED BOTTOM FOOTER (exact auto-measured height — NEVER clips at bottom!)
        egui::TopBottomPanel::bottom("chat_footer_panel")
            .frame(Frame::NONE.inner_margin(Margin {
                left: 0,
                right: 0,
                top: 4,
                bottom: 2,
            }))
            .show_separator_line(true)
            .show_inside(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 5.0;

                // Controls row: AUTO-SCROLL + count/150 + CLR
                ui.horizontal(|ui| {
                    ui.checkbox(
                        &mut self.chat_autoscroll,
                        theme::mono("AUTO-SCROLL", 10.0, theme::TEXT_SECONDARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::hud_button(ui, "CLR", false).clicked() {
                            self.chat_messages.clear();
                            self.chat_reconciler.clear();
                        }
                        ui.label(theme::mono(
                            format!("{:03}/{MAX_CHAT_MESSAGES}", self.chat_messages.len()),
                            10.0,
                            theme::TEXT_MUTED,
                        ));
                    });
                });

                // Collapsible Emote Picker
                if self.emote_picker_open {
                    self.ui_emote_picker(ui, ctx, elapsed_ms);
                }

                // Compact live emote preview strip when typing
                if let Some(segs) = &preview_segs {
                    Frame::new()
                        .fill(theme::BG_VOID)
                        .stroke(Stroke::new(1.0_f32, theme::BORDER_HAIRLINE))
                        .inner_margin(Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.set_min_width((ui.available_width() - 14.0).max(80.0));
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(5.0, 2.0);
                                ui.label(theme::mono("PREVIEW:", 9.0, theme::TEXT_MUTED));
                                for seg in segs {
                                    if let ChatSegment::Emote { key, name, .. } = seg {
                                        if let Some(uploaded) = self.emote_cache.get(key) {
                                            let tex = uploaded.texture_at(elapsed_ms);
                                            let mut size = uploaded.size_for_height(20.0);
                                            if size.x > 48.0 {
                                                size *= 48.0 / size.x;
                                            }
                                            ui.add(Image::from_texture((tex.id(), size)))
                                                .on_hover_text(name);
                                        } else {
                                            ui.label(theme::mono(
                                                name,
                                                10.0,
                                                theme::SPECTRAL_CYAN,
                                            ));
                                        }
                                    }
                                }
                            });
                        });
                }

                if let Some(err) = &self.chat_send_error {
                    ui.label(theme::mono(err, 10.0, theme::SPECTRAL_RED));
                }

                let is_logged_in = self.config.oauth_tokens.is_some();
                let can_chat = is_logged_in && self.active.is_some() && !self.chat_sending;
                let composer_id = egui::Id::new("chat_composer_input");
                let composer_focused = ctx.memory(|m| m.has_focus(composer_id));

                // Compute / update emote autocomplete suggestions (Tab or `:prefix`)
                let mut ac_suggestions: Vec<EmoteInfo> = Vec::new();
                if can_chat {
                    if let Some((_, tok)) = self.current_chat_token() {
                        let tok_owned = tok.to_string();
                        if tok_owned != self.emote_ac_last_token {
                            self.emote_ac_last_token = tok_owned.clone();
                            self.emote_ac_idx = 0;
                            if tok_owned.starts_with(':') && tok_owned.len() >= 2 {
                                self.emote_ac_open = true;
                            }
                        }
                        if self.emote_ac_open {
                            ac_suggestions = self.emote_set.suggest_emotes(&tok_owned, 6);
                            if ac_suggestions.is_empty() {
                                self.emote_ac_open = false;
                            } else {
                                if self.emote_ac_idx >= ac_suggestions.len() {
                                    self.emote_ac_idx = 0;
                                }
                                self.queue_emote_info_downloads(ctx, &ac_suggestions);
                            }
                        }
                    } else {
                        self.emote_ac_open = false;
                        self.emote_ac_idx = 0;
                        self.emote_ac_last_token.clear();
                    }

                    // Consume Tab / ArrowUp / ArrowDown / Enter / Escape ONLY when composer is focused
                    // (TextEdit uses `.lock_focus(true)` so Tab/Arrows keep focus inside composer).
                    if !composer_focused {
                        self.emote_ac_open = false;
                    } else {
                        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Tab)) {
                            if self.emote_ac_open && !ac_suggestions.is_empty() {
                                let chosen = ac_suggestions[self.emote_ac_idx].clone();
                                self.apply_emote_completion(ctx, &chosen);
                                ac_suggestions.clear();
                            } else if let Some((_, tok)) = self.current_chat_token() {
                                let matches = self.emote_set.suggest_emotes(tok, 6);
                                if matches.len() == 1 {
                                    self.apply_emote_completion(ctx, &matches[0]);
                                } else if !matches.is_empty() {
                                    self.emote_ac_open = true;
                                    self.emote_ac_idx = 0;
                                    self.queue_emote_info_downloads(ctx, &matches);
                                    ac_suggestions = matches;
                                    ctx.memory_mut(|m| m.request_focus(composer_id));
                                }
                            }
                        }

                        if self.emote_ac_open && !ac_suggestions.is_empty() {
                            if ctx.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown)
                            }) {
                                self.emote_ac_idx =
                                    (self.emote_ac_idx + 1) % ac_suggestions.len();
                                ctx.memory_mut(|m| m.request_focus(composer_id));
                            }
                            if ctx.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp)
                            }) {
                                self.emote_ac_idx = if self.emote_ac_idx == 0 {
                                    ac_suggestions.len() - 1
                                } else {
                                    self.emote_ac_idx - 1
                                };
                                ctx.memory_mut(|m| m.request_focus(composer_id));
                            }
                            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
                                let chosen = ac_suggestions[self.emote_ac_idx].clone();
                                self.apply_emote_completion(ctx, &chosen);
                                ac_suggestions.clear();
                            }
                            if ctx.input_mut(|i| {
                                i.consume_key(egui::Modifiers::NONE, Key::Escape)
                            }) {
                                self.emote_ac_open = false;
                                ac_suggestions.clear();
                                ctx.memory_mut(|m| m.request_focus(composer_id));
                            }
                        }
                    }
                }

                // Autocomplete Suggestion Popup (above composer, auto-measured by TopBottomPanel)
                if self.emote_ac_open && !ac_suggestions.is_empty() {
                    let mut clicked_emote: Option<EmoteInfo> = None;
                    let popup_w = (ui.available_width() - 12.0).max(140.0);
                    Frame::new()
                        .fill(theme::BG_VOID)
                        .stroke(Stroke::new(1.0_f32, theme::SPECTRAL_CYAN))
                        .inner_margin(Margin::same(5))
                        .show(ui, |ui| {
                            ui.set_min_width(popup_w);
                            ui.set_max_width(popup_w);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(theme::mono(
                                    "EMOTES // ↑↓ MOVER • TAB/ENTER ELEGIR • ESC",
                                    9.0,
                                    theme::TEXT_MUTED,
                                ));
                                ui.add_space(2.0);
                                for (idx, item) in ac_suggestions.iter().enumerate() {
                                    let selected = idx == self.emote_ac_idx;
                                    let row_bg = if selected {
                                        Color32::from_rgb(0x14, 0x22, 0x2A)
                                    } else {
                                        theme::BG_PANEL
                                    };
                                    let row_stroke = if selected {
                                        Stroke::new(1.0_f32, theme::SPECTRAL_CYAN)
                                    } else {
                                        Stroke::new(1.0_f32, theme::BORDER_HAIRLINE)
                                    };
                                    let row_resp = Frame::new()
                                        .fill(row_bg)
                                        .stroke(row_stroke)
                                        .inner_margin(Margin::symmetric(6, 3))
                                        .show(ui, |ui| {
                                            ui.set_min_width((popup_w - 14.0).max(120.0));
                                            ui.set_max_width((popup_w - 14.0).max(120.0));
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                if let Some(uploaded) =
                                                    self.emote_cache.get(&item.key)
                                                {
                                                    let tex = uploaded.texture_at(elapsed_ms);
                                                    let mut sz = uploaded.size_for_height(20.0);
                                                    if sz.x > 38.0 {
                                                        sz *= 38.0 / sz.x;
                                                    }
                                                    ui.add(Image::from_texture((tex.id(), sz)));
                                                } else {
                                                    ui.allocate_exact_size(
                                                        Vec2::new(20.0, 20.0),
                                                        Sense::hover(),
                                                    );
                                                }
                                                ui.label(theme::mono_bold(
                                                    truncate_chars(&item.name, 20),
                                                    11.0,
                                                    if selected {
                                                        theme::SPECTRAL_CYAN
                                                    } else {
                                                        theme::TEXT_PRIMARY
                                                    },
                                                ));
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        let (tag, col) = if item.is_kick_native {
                                                            ("KICK", theme::SPECTRAL_GREEN)
                                                        } else {
                                                            ("7TV", theme::SPECTRAL_CYAN)
                                                        };
                                                        ui.label(theme::mono(tag, 9.0, col));
                                                    },
                                                );
                                            });
                                        })
                                        .response;

                                    let interact = ui.interact(
                                        row_resp.rect,
                                        ui.id().with(("ac_row", idx, &item.key)),
                                        Sense::click(),
                                    );
                                    if interact.hovered() {
                                        self.emote_ac_idx = idx;
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if interact.clicked() {
                                        clicked_emote = Some(item.clone());
                                    }
                                }
                            });
                        });
                    if let Some(em) = clicked_emote {
                        self.apply_emote_completion(ctx, &em);
                    }
                }

                // Chat Composer (OAuth) with permanent stable ID so focus NEVER drops when preview/picker toggles!
                if !is_logged_in {
                    if theme::hud_button_sized(
                        ui,
                        [ui.available_width(), 28.0],
                        "LOGIN OAUTH EN [SYS] PARA CHATEAR",
                        10.0,
                        false,
                    )
                    .clicked()
                    {
                        self.sidebar_tab = SidebarTab::Settings;
                        self.oauth_setup_open = true;
                    }
                } else {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if theme::hud_button(ui, "EMOTES", self.emote_picker_open).clicked() {
                            self.emote_picker_open = !self.emote_picker_open;
                            self.emote_picker_page = 0;
                            self.refresh_picker_emote_thumbs(ctx);
                        }

                        let tx_w = 40.0;
                        let input_w = (ui.available_width() - tx_w - 6.0).max(80.0);
                        let resp = ui.add_enabled(
                            can_chat,
                            TextEdit::singleline(&mut self.chat_input)
                                .id(composer_id)
                                .lock_focus(true)
                                .desired_width(input_w)
                                .vertical_align(Align::Center)
                                .margin(Margin::symmetric(8, 5))
                                .hint_text("TX // MENSAJE (TAB = EMOTES)...")
                                .font(egui::FontId::monospace(11.0)),
                        );
                        if resp.lost_focus()
                            && ui.input(|i| i.key_pressed(Key::Enter))
                            && can_chat
                            && !self.emote_ac_open
                        {
                            self.send_chat_message(ctx);
                            ctx.memory_mut(|m| m.request_focus(composer_id));
                        }

                        let can_send = can_chat && !self.chat_input.trim().is_empty();
                        if theme::primary_button(ui, "TX", can_send).clicked() {
                            self.send_chat_message(ctx);
                            ctx.memory_mut(|m| m.request_focus(composer_id));
                        }
                    });
                }
            });

        // 2. CENTRAL CHAT MESSAGE FEED (fills 100% of remaining space above the pinned footer)
        egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show_inside(ui, |ui| {
                let feed_rect = ui.available_rect_before_wrap();
                if self.chat_messages.is_empty() {
                    let painter = ui.painter_at(feed_rect);
                    painter.text(
                        egui::pos2(feed_rect.center().x, feed_rect.center().y - 12.0),
                        egui::Align2::CENTER_CENTER,
                        "NO SIGNAL // CHAT",
                        egui::FontId::monospace(12.0),
                        theme::TEXT_SECONDARY,
                    );
                    painter.text(
                        egui::pos2(feed_rect.center().x, feed_rect.center().y + 10.0),
                        egui::Align2::CENTER_CENTER,
                        "Abrí un canal en vivo para ver el chat.",
                        egui::FontId::proportional(11.0),
                        theme::TEXT_MUTED,
                    );
                } else {
                    let msg_w = (feed_rect.width() - 12.0).max(160.0);
                    let mut missing_emotes: Vec<(String, String, bool)> = Vec::new();
                    ScrollArea::vertical()
                        .id_salt("chat_feed_scroll")
                        .hscroll(false)
                        .auto_shrink([false, false])
                        .stick_to_bottom(self.chat_autoscroll)
                        .show(ui, |ui| {
                            ui.set_width(msg_w);
                            ui.set_max_width(msg_w);
                            ui.spacing_mut().item_spacing.y = 3.0;
                            for (idx, msg) in self.chat_messages.iter().enumerate() {
                                let row_bg = if idx % 2 == 0 {
                                    theme::BG_PANEL
                                } else {
                                    theme::BG_CARD
                                };
                                Frame::new()
                                    .fill(row_bg)
                                    .inner_margin(Margin::symmetric(6, 4))
                                    .show(ui, |ui| {
                                        ui.set_min_width((msg_w - 12.0).max(120.0));
                                        ui.set_max_width((msg_w - 12.0).max(120.0));
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = egui::vec2(4.0, 2.0);
                                            ui.label(
                                                RichText::new(format!("{}:", msg.sender))
                                                    .strong()
                                                    .size(13.0)
                                                    .color(msg.color),
                                            );
                                            for seg in &msg.segments {
                                                match seg {
                                                    ChatSegment::Text(t) => {
                                                        for word in t.split_whitespace() {
                                                            ui.label(
                                                                RichText::new(word)
                                                                    .size(13.0)
                                                                    .color(theme::TEXT_PRIMARY),
                                                            );
                                                        }
                                                    }
                                                    ChatSegment::Emote {
                                                        key,
                                                        name,
                                                        url,
                                                        animated,
                                                    } => {
                                                        if let Some(uploaded) =
                                                            self.emote_cache.get(key)
                                                        {
                                                            let tex =
                                                                uploaded.texture_at(elapsed_ms);
                                                            let mut size =
                                                                uploaded.size_for_height(22.0);
                                                            if size.x > 54.0 {
                                                                let s = 54.0 / size.x;
                                                                size *= s;
                                                            }
                                                            ui.add(Image::from_texture((
                                                                tex.id(),
                                                                size,
                                                            )))
                                                            .on_hover_text(name);
                                                        } else {
                                                            missing_emotes.push((
                                                                key.clone(),
                                                                url.clone(),
                                                                *animated,
                                                            ));
                                                            ui.label(theme::mono(
                                                                format!(":{name}:"),
                                                                11.0,
                                                                theme::SPECTRAL_CYAN,
                                                            ));
                                                        }
                                                    }
                                                }
                                            }
                                            if msg.pending {
                                                ui.label(theme::mono(
                                                    "...",
                                                    10.0,
                                                    theme::TEXT_MUTED,
                                                ));
                                            }
                                        });
                                    });
                            }
                        });
                    for (k, u, a) in missing_emotes {
                        self.spawn_emote_fetch(ctx, &k, &u, a);
                    }
                }
            });
    }

    fn ui_emote_picker(&mut self, ui: &mut Ui, ctx: &egui::Context, elapsed_ms: u64) {
        let mut insert_text: Option<String> = None;
        let mut need_refresh = false;
        let picker_inner_w = (ui.available_width() - 14.0).max(140.0);

        Frame::new()
            .fill(theme::BG_VOID)
            .stroke(Stroke::new(1.0_f32, theme::BORDER_STRONG))
            .inner_margin(Margin::same(6))
            .show(ui, |ui| {
                ui.set_min_width(picker_inner_w);
                ui.set_max_width(picker_inner_w);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 5.0;

                    // Picker tabs + Search
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if theme::hud_button(
                            ui,
                            "7TV",
                            self.emote_picker_tab == EmotePickerTab::SevenTv,
                        )
                        .clicked()
                        {
                            self.emote_picker_tab = EmotePickerTab::SevenTv;
                            self.emote_picker_page = 0;
                            need_refresh = true;
                        }
                        if theme::hud_button(
                            ui,
                            "KICK",
                            self.emote_picker_tab == EmotePickerTab::Kick,
                        )
                        .clicked()
                        {
                            self.emote_picker_tab = EmotePickerTab::Kick;
                            self.emote_picker_page = 0;
                            need_refresh = true;
                        }
                        let resp = ui.add(
                            TextEdit::singleline(&mut self.emote_picker_query)
                                .id(egui::Id::new("emote_picker_search"))
                                .desired_width(ui.available_width())
                                .vertical_align(Align::Center)
                                .margin(Margin::symmetric(6, 4))
                                .hint_text("Filtrar...")
                                .font(egui::FontId::monospace(11.0)),
                        );
                        if resp.changed() {
                            self.emote_picker_page = 0;
                            need_refresh = true;
                        }
                    });

                    let (items, total, total_pages) = self.picker_page_items();
                    if self.emote_picker_page >= total_pages {
                        self.emote_picker_page = total_pages.saturating_sub(1);
                    }

                    // Emote Grid (clamped width so scrollbar never clips)
                    let grid_w = (picker_inner_w - 10.0).max(120.0);
                    ScrollArea::vertical()
                        .id_salt("emote_picker_grid")
                        .hscroll(false)
                        .max_height(132.0)
                        .show(ui, |ui| {
                            ui.set_width(grid_w);
                            ui.set_max_width(grid_w);
                            if items.is_empty() {
                                ui.label(theme::mono(
                                    "Sin emotes para mostrar.",
                                    11.0,
                                    theme::TEXT_MUTED,
                                ));
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                                    for item in &items {
                                        let clicked = if let Some(uploaded) =
                                            self.emote_cache.get(&item.key)
                                        {
                                            let tex = uploaded.texture_at(elapsed_ms);
                                            let mut size = uploaded.size_for_height(24.0);
                                            if size.x > 44.0 {
                                                size *= 44.0 / size.x;
                                            }
                                            ui.add(
                                                Button::image(Image::from_texture((
                                                    tex.id(),
                                                    size,
                                                )))
                                                .corner_radius(CornerRadius::ZERO),
                                            )
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .on_hover_text(&item.name)
                                            .clicked()
                                        } else {
                                            ui.add(
                                                Button::new(theme::mono(
                                                    truncate_chars(&item.name, 6),
                                                    9.0,
                                                    theme::TEXT_MUTED,
                                                ))
                                                .corner_radius(CornerRadius::ZERO),
                                            )
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .on_hover_text(&item.name)
                                            .clicked()
                                        };
                                        if clicked {
                                            insert_text = Some(item.insert_text.clone());
                                        }
                                    }
                                });
                            }
                        });

                    // Pagination bar
                    ui.horizontal(|ui| {
                        ui.label(theme::mono(
                            format!(
                                "{total} EMOTES • PÁG {}/{total_pages}",
                                self.emote_picker_page + 1
                            ),
                            10.0,
                            theme::TEXT_MUTED,
                        ));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::hud_button(ui, ">", false).clicked()
                                && self.emote_picker_page + 1 < total_pages
                            {
                                self.emote_picker_page += 1;
                                need_refresh = true;
                            }
                            if theme::hud_button(ui, "<", false).clicked()
                                && self.emote_picker_page > 0
                            {
                                self.emote_picker_page -= 1;
                                need_refresh = true;
                            }
                        });
                    });
                });
            });

        if let Some(txt) = insert_text {
            if !self.chat_input.is_empty() && !self.chat_input.ends_with(' ') {
                self.chat_input.push(' ');
            }
            self.chat_input.push_str(&txt);
            self.chat_input.push(' ');
            // Return focus to chat composer so user can keep typing immediately
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("chat_composer_input")));
        }
        if need_refresh {
            self.refresh_picker_emote_thumbs(ctx);
        }
    }

    fn ui_favs_tab(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let mut launch_slug: Option<String> = None;
        let mut remove_slug: Option<String> = None;
        let mut add_fav_slug: Option<String> = None;

        ui.horizontal(|ui| {
            ui.label(theme::mono_bold("FAVORITOS", 12.0, theme::SPECTRAL_CYAN));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let lbl = if self.previews_inflight > 0 { "..." } else { "REFRESH" };
                if theme::hud_button(ui, lbl, false).clicked() {
                    self.trigger_refresh_previews(ctx);
                }
            });
        });

        ui.add_space(6.0);

        // Fixed inner width reserving 12px for the vertical scrollbar so rows NEVER grow or clip
        let list_w = (ui.available_width() - 12.0).max(160.0);
        let x_btn_w = 28.0_f32;
        let card_outer_w = (list_w - x_btn_w - 6.0).max(120.0);
        let card_inner_w = (card_outer_w - 18.0).max(100.0);

        ScrollArea::vertical()
            .id_salt("favs_sidebar_scroll")
            .hscroll(false)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(list_w);
                ui.set_max_width(list_w);
                ui.spacing_mut().item_spacing.y = 6.0;

                if self.config.favorites.is_empty() {
                    theme::module_card().show(ui, |ui| {
                        ui.set_min_width((list_w - 22.0).max(120.0));
                        ui.set_max_width((list_w - 22.0).max(120.0));
                        ui.label(theme::mono(
                            "Sin favoritos todavía. Usá '+ FAV' arriba o agregalos en [SYS].",
                            11.0,
                            theme::TEXT_MUTED,
                        ));
                    });
                } else {
                    // Sort live channels first, then by viewer count desc, then alphabetically
                    let mut favs = self.config.favorites.clone();
                    favs.sort_by(|a, b| {
                        let pa = self.channel_previews.get(a);
                        let pb = self.channel_previews.get(b);
                        let la = pa.is_some_and(|p| p.info.is_live);
                        let lb = pb.is_some_and(|p| p.info.is_live);
                        let va = pa.and_then(|p| p.info.viewers).unwrap_or(0);
                        let vb = pb.and_then(|p| p.info.viewers).unwrap_or(0);
                        lb.cmp(&la).then_with(|| vb.cmp(&va)).then_with(|| a.cmp(b))
                    });

                    for slug in favs {
                        let prev = self.channel_previews.get(&slug);
                        let is_live = prev.is_some_and(|p| p.info.is_live);
                        let viewers = prev.and_then(|p| p.info.viewers);
                        let cat = prev.and_then(|p| p.info.category.clone());

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;

                            let frame_resp = Frame::new()
                                .fill(theme::BG_CARD)
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if is_live {
                                        theme::BORDER_STRONG
                                    } else {
                                        theme::BORDER_HAIRLINE
                                    },
                                ))
                                .inner_margin(Margin::symmetric(8, 7))
                                .show(ui, |ui| {
                                    ui.set_min_width(card_inner_w);
                                    ui.set_max_width(card_inner_w);
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 3.0;
                                        ui.horizontal(|ui| {
                                            theme::draw_led(
                                                ui,
                                                if is_live {
                                                    theme::SPECTRAL_GREEN
                                                } else {
                                                    theme::TEXT_DISABLED
                                                },
                                                6.0,
                                            );
                                            ui.label(theme::mono_bold(
                                                truncate_chars(&slug.to_uppercase(), 15),
                                                12.0,
                                                if is_live {
                                                    theme::TEXT_PRIMARY
                                                } else {
                                                    theme::TEXT_SECONDARY
                                                },
                                            ));
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if is_live {
                                                        if let Some(v) = viewers {
                                                            ui.label(theme::mono_bold(
                                                                format!("{v}"),
                                                                11.0,
                                                                theme::SPECTRAL_CYAN,
                                                            ));
                                                        }
                                                    } else {
                                                        ui.label(theme::mono(
                                                            "OFF",
                                                            10.0,
                                                            theme::TEXT_MUTED,
                                                        ));
                                                    }
                                                },
                                            );
                                        });

                                        if is_live
                                            && let Some(c) = cat
                                        {
                                            ui.label(theme::mono(
                                                truncate_chars(&c.to_uppercase(), 24),
                                                10.0,
                                                theme::SPECTRAL_GREEN,
                                            ));
                                        }
                                    });
                                })
                                .response;

                            let click = ui.interact(
                                frame_resp.rect,
                                ui.id().with(("fav_row", &slug)),
                                Sense::click(),
                            );
                            if click.hovered() {
                                ui.painter().rect_stroke(
                                    frame_resp.rect,
                                    CornerRadius::ZERO,
                                    Stroke::new(1.0_f32, theme::SPECTRAL_CYAN),
                                    egui::StrokeKind::Inside,
                                );
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if click.clicked() {
                                launch_slug = Some(slug.clone());
                            }

                            if theme::danger_button_sized(
                                ui,
                                [x_btn_w, frame_resp.rect.height().max(26.0)],
                                "X",
                            )
                            .clicked()
                            {
                                remove_slug = Some(slug);
                            }
                        });
                    }
                }

                // History section
                if !self.config.recent_channels.is_empty() {
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(theme::mono_bold(
                            format!("HISTORIAL ({})", self.config.recent_channels.len()),
                            11.0,
                            theme::TEXT_SECONDARY,
                        ));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::hud_button(ui, "CLR", false).clicked() {
                                self.config.clear_recent();
                            }
                        });
                    });

                    for slug in self.config.recent_channels.clone() {
                        let already_fav = self.config.favorites.iter().any(|f| f == &slug);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let btn_w = if already_fav {
                                list_w
                            } else {
                                (list_w - x_btn_w - 6.0).max(100.0)
                            };
                            if theme::hud_button_sized(
                                ui,
                                [btn_w, 26.0],
                                &slug.to_uppercase(),
                                11.0,
                                true,
                            )
                            .clicked()
                            {
                                launch_slug = Some(slug.clone());
                            }
                            if !already_fav
                                && theme::hud_button_sized(ui, [x_btn_w, 26.0], "+", 11.0, false)
                                    .clicked()
                            {
                                add_fav_slug = Some(slug);
                            }
                        });
                    }
                }
            });

        if let Some(s) = remove_slug {
            self.config.remove_favorite(&s);
        }
        if let Some(s) = add_fav_slug
            && self.config.add_favorite(&s)
        {
            self.trigger_refresh_previews(ctx);
        }
        if let Some(s) = launch_slug {
            self.launch_channel(ctx, s);
        }
    }

    fn ui_sys_tab(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let content_w = (ui.available_width() - 12.0).max(160.0);
        ScrollArea::vertical()
            .id_salt("sys_sidebar_scroll")
            .hscroll(false)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(content_w);
                ui.set_max_width(content_w);
                ui.spacing_mut().item_spacing.y = 8.0;

                // 1. LOW-RAM PROFILE
                ui.label(theme::mono_bold(
                    "SYS // PERFIL LOW-RAM",
                    12.0,
                    theme::SPECTRAL_CYAN,
                ));
                ui.label(
                    RichText::new("Aplica al abrir el próximo stream.")
                        .size(11.0)
                        .color(theme::TEXT_MUTED),
                );

                ui.horizontal(|ui| {
                    ui.label(theme::mono("CALIDAD:", 11.0, theme::TEXT_SECONDARY));
                    let mut selected = self.config.default_quality.clone();
                    ComboBox::from_id_salt("sys_quality_combo")
                        .selected_text(theme::mono_bold(&selected, 11.0, theme::TEXT_PRIMARY))
                        .show_ui(ui, |ui| {
                            for &q in QUALITY_PRESETS {
                                if ui
                                    .selectable_value(
                                        &mut selected,
                                        q.to_string(),
                                        theme::mono(q, 11.0, theme::TEXT_PRIMARY),
                                    )
                                    .changed()
                                {
                                    self.config.default_quality = selected.clone();
                                    self.config.save();
                                }
                            }
                        });
                });

                ui.horizontal(|ui| {
                    ui.label(theme::mono("CACHÉ MIB:", 11.0, theme::TEXT_SECONDARY));
                    let mut cache = self.config.max_cache_mb;
                    ComboBox::from_id_salt("sys_cache_combo")
                        .selected_text(theme::mono_bold(
                            format!("{cache}"),
                            11.0,
                            theme::TEXT_PRIMARY,
                        ))
                        .show_ui(ui, |ui| {
                            for &mb in CACHE_PRESETS {
                                if ui
                                    .selectable_value(
                                        &mut cache,
                                        mb,
                                        theme::mono(format!("{mb} MiB"), 11.0, theme::TEXT_PRIMARY),
                                    )
                                    .changed()
                                {
                                    self.config.max_cache_mb = cache;
                                    self.config.save();
                                }
                            }
                        });
                });

                if ui
                    .checkbox(
                        &mut self.config.low_latency,
                        theme::mono("BAJA LATENCIA (LHLS)", 11.0, theme::TEXT_PRIMARY),
                    )
                    .changed()
                {
                    self.config.save();
                }

                if ui
                    .checkbox(
                        &mut self.config.no_osc,
                        theme::mono("SIN BARRA LUA DE MPV", 11.0, theme::TEXT_PRIMARY),
                    )
                    .changed()
                {
                    self.config.save();
                }

                if ui
                    .checkbox(
                        &mut self.config.audio_only,
                        theme::mono("MODO SOLO AUDIO", 11.0, theme::TEXT_PRIMARY),
                    )
                    .changed()
                {
                    self.config.save();
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                // 2. GUIDED KICK OAUTH WIZARD
                ui.label(theme::mono_bold(
                    "CUENTA // CHAT DE KICK",
                    12.0,
                    theme::SPECTRAL_CYAN,
                ));

                let is_logged_in = self.config.oauth_tokens.is_some();
                if let Some(tokens) = self.config.oauth_tokens.clone() {
                    let uname = tokens.username.as_deref().unwrap_or("KICK USER");
                    theme::module_card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            theme::draw_led(ui, theme::SPECTRAL_GREEN, 7.0);
                            ui.label(theme::mono_bold(
                                format!("CONECTADO // @{}", uname.to_uppercase()),
                                11.0,
                                theme::SPECTRAL_GREEN,
                            ));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if theme::danger_button(ui, "SALIR").clicked() {
                                    self.config.oauth_tokens = None;
                                    self.config.save();
                                    self.auth_status = Some("Sesión cerrada.".into());
                                }
                            });
                        });
                    });

                    let toggle_lbl = if self.oauth_setup_open {
                        "v OCULTAR CREDENCIALES"
                    } else {
                        "> EDITAR CREDENCIALES"
                    };
                    if theme::hud_button_sized(
                        ui,
                        [ui.available_width(), 26.0],
                        toggle_lbl,
                        10.0,
                        true,
                    )
                    .clicked()
                    {
                        self.oauth_setup_open = !self.oauth_setup_open;
                    }
                } else {
                    ui.label(
                        RichText::new(
                            "Configuración única (2 min) para enviar mensajes con la API oficial de Kick:",
                        )
                        .size(11.0)
                        .color(theme::TEXT_MUTED),
                    );
                }

                if !is_logged_in || self.oauth_setup_open {
                    // Step 1
                    theme::module_card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 5.0;
                            ui.label(theme::mono_bold(
                                "PASO 1 // CREÁ TU APP EN KICK",
                                10.0,
                                theme::SPECTRAL_CYAN,
                            ));
                            ui.label(
                                RichText::new("Abrí Developer, tocá 'Create new' y activá:")
                                    .size(11.0)
                                    .color(theme::TEXT_SECONDARY),
                            );
                            ui.label(theme::mono(
                                "• Read user information\n• Write to Chat feed",
                                10.0,
                                theme::TEXT_MUTED,
                            ));
                            if theme::hud_button_sized(
                                ui,
                                [ui.available_width(), 26.0],
                                "ABRIR KICK DEVELOPER ->",
                                10.0,
                                false,
                            )
                            .clicked()
                            {
                                open_external_url("https://kick.com/settings/developer");
                            }
                        });
                    });

                    // Step 2
                    theme::module_card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 5.0;
                            ui.label(theme::mono_bold(
                                "PASO 2 // PEGÁ ESTA REDIRECT URL",
                                10.0,
                                theme::SPECTRAL_CYAN,
                            ));
                            ui.horizontal(|ui| {
                                Frame::new()
                                    .fill(theme::BG_VOID)
                                    .stroke(Stroke::new(1.0_f32, theme::BORDER_HAIRLINE))
                                    .inner_margin(Margin::symmetric(6, 5))
                                    .show(ui, |ui| {
                                        ui.label(theme::mono(
                                            OAUTH_REDIRECT_URI,
                                            10.0,
                                            theme::SPECTRAL_YELLOW,
                                        ));
                                    });
                                let lbl = if self.redirect_copied {
                                    "COPIADO"
                                } else {
                                    "COPIAR"
                                };
                                if theme::hud_button(ui, lbl, self.redirect_copied).clicked() {
                                    ctx.copy_text(OAUTH_REDIRECT_URI.to_string());
                                    self.redirect_copied = true;
                                }
                            });
                        });
                    });

                    // Step 3
                    theme::module_card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            ui.label(theme::mono_bold(
                                "PASO 3 // CREDENCIALES Y LOGIN",
                                10.0,
                                theme::SPECTRAL_CYAN,
                            ));
                            ui.label(theme::mono("CLIENT ID", 10.0, theme::TEXT_SECONDARY));
                            if ui
                                .add(
                                    TextEdit::singleline(&mut self.config.kick_client_id)
                                        .desired_width(ui.available_width())
                                        .hint_text("Pegá el Client ID de Kick...")
                                        .font(egui::FontId::monospace(11.0)),
                                )
                                .changed()
                            {
                                self.config.save();
                            }

                            ui.label(theme::mono("CLIENT SECRET", 10.0, theme::TEXT_SECONDARY));
                            if ui
                                .add(
                                    TextEdit::singleline(&mut self.config.kick_client_secret)
                                        .password(true)
                                        .desired_width(ui.available_width())
                                        .hint_text("Pegá el Client Secret de Kick...")
                                        .font(egui::FontId::monospace(11.0)),
                                )
                                .changed()
                            {
                                self.config.save();
                            }

                            if !is_logged_in {
                                let can_login = !self.auth_in_progress
                                    && !self.config.kick_client_id.trim().is_empty()
                                    && !self.config.kick_client_secret.trim().is_empty();
                                let lbl = if self.auth_in_progress {
                                    "ESPERANDO NAVEGADOR..."
                                } else {
                                    "INICIAR SESIÓN CON KICK"
                                };
                                if theme::primary_button_sized(
                                    ui,
                                    [ui.available_width(), 30.0],
                                    lbl,
                                    can_login,
                                )
                                .clicked()
                                {
                                    self.start_oauth_login(ctx);
                                }
                            }
                        });
                    });
                }

                if let Some(status) = &self.auth_status {
                    ui.label(theme::mono(
                        status,
                        11.0,
                        if status.starts_with("Error:") {
                            theme::SPECTRAL_RED
                        } else {
                            theme::SPECTRAL_GREEN
                        },
                    ));
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                // 3. FRIENDLY FAVORITES / FOLLOWED CHANNELS IMPORT
                ui.label(theme::mono_bold(
                    "FAVS // AGREGAR CANALES",
                    12.0,
                    theme::SPECTRAL_CYAN,
                ));
                ui.label(
                    RichText::new(
                        "Pegá nombres o links (ej. kick.com/elmiillor), separados por coma, espacio o línea:",
                    )
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
                );

                ui.horizontal(|ui| {
                    let btn_w = 60.0;
                    let in_w = (ui.available_width() - btn_w - 6.0).max(80.0);
                    let resp = ui.add(
                        TextEdit::singleline(&mut self.import_bulk_input)
                            .desired_width(in_w)
                            .hint_text("elmiillor, kick.com/grafo...")
                            .font(egui::FontId::monospace(11.0)),
                    );
                    let submit = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let can_sumar = !self.import_bulk_input.trim().is_empty();
                    if submit || theme::primary_button(ui, "SUMAR", can_sumar).clicked() {
                        self.run_import_bulk(ctx);
                    }
                });

                if theme::hud_button_sized(
                    ui,
                    [ui.available_width(), 26.0],
                    "ABRIR MIS SEGUIDOS EN KICK ->",
                    10.0,
                    false,
                )
                .clicked()
                {
                    open_external_url("https://kick.com/following");
                }

                let adv_lbl = if self.advanced_import_open {
                    "v OCULTAR IMPORTACIÓN AVANZADA (F12)"
                } else {
                    "> IMPORTACIÓN AVANZADA (COOKIE F12)"
                };
                if theme::hud_button_sized(
                    ui,
                    [ui.available_width(), 26.0],
                    adv_lbl,
                    10.0,
                    true,
                )
                .clicked()
                {
                    self.advanced_import_open = !self.advanced_import_open;
                }

                if self.advanced_import_open {
                    theme::module_card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 5.0;
                            ui.label(
                                RichText::new(
                                    "Importación automática única (el token NO se guarda en disco):",
                                )
                                .size(11.0)
                                .color(theme::TEXT_SECONDARY),
                            );
                            ui.label(
                                RichText::new(
                                    "1. En kick.com logueado, apretá F12 -> Application -> Cookies -> kick.com.",
                                )
                                .size(10.0)
                                .color(theme::TEXT_MUTED),
                            );
                            ui.label(
                                RichText::new("2. Copiá 'session_token' y pegalo acá:")
                                    .size(10.0)
                                    .color(theme::TEXT_MUTED),
                            );
                            ui.horizontal(|ui| {
                                let btn_w = 76.0;
                                let in_w = (ui.available_width() - btn_w - 6.0).max(80.0);
                                ui.add(
                                    TextEdit::singleline(&mut self.import_token_input)
                                        .password(true)
                                        .desired_width(in_w)
                                        .hint_text("session_token...")
                                        .font(egui::FontId::monospace(11.0)),
                                );
                                let can_imp = !self.import_in_progress
                                    && !self.import_token_input.trim().is_empty();
                                let lbl = if self.import_in_progress {
                                    "..."
                                } else {
                                    "IMPORTAR"
                                };
                                if theme::primary_button(ui, lbl, can_imp).clicked() {
                                    self.run_import_followed(ctx);
                                }
                            });
                        });
                    });
                }

                if let Some(status) = &self.import_status {
                    ui.label(theme::mono(
                        status,
                        11.0,
                        if status.starts_with("Error:") {
                            theme::SPECTRAL_RED
                        } else {
                            theme::SPECTRAL_GREEN
                        },
                    ));
                }
            });
    }
}

// ============================================================================
// HELPERS
// ============================================================================

fn friendly_kick_error(err: &KickError, target: &str) -> String {
    match err {
        KickError::InvalidChannel(_) => {
            "El nombre o link del canal no es válido. Revisalo e intentá de nuevo.".into()
        }
        KickError::Offline(slug) => {
            format!("El canal '{slug}' no está en vivo en este momento.")
        }
        KickError::Http(e) => {
            if let Some(status) = e.status() {
                match status.as_u16() {
                    404 => format!("No se encontró el canal '{target}' o no está en vivo."),
                    403 | 429 => {
                        "Kick bloqueó temporalmente la consulta. Probá de nuevo en unos segundos."
                            .into()
                    }
                    500..=599 => {
                        "Kick está teniendo problemas en sus servidores. Probá en un rato.".into()
                    }
                    code => format!("Error al conectar con Kick (código HTTP {code})."),
                }
            } else if e.is_timeout() {
                "Se agotó el tiempo de espera al conectar con Kick. Revisá tu conexión.".into()
            } else if e.is_connect() {
                "No se pudo conectar con Kick. Revisá tu conexión a internet.".into()
            } else {
                "Error de red al consultar Kick. Probá de nuevo.".into()
            }
        }
        KickError::CloudflareBlocked(_) => {
            "Kick bloqueó la consulta temporalmente (Cloudflare). Probá de nuevo en unos segundos."
                .into()
        }
        KickError::Parse(_) => {
            format!("No se pudo leer la información del canal '{target}'.")
        }
    }
}

fn friendly_hls_error(err: &KickError, channel_name: &str) -> String {
    match err {
        KickError::Http(e) => {
            if let Some(status) = e.status() {
                match status.as_u16() {
                    403 | 404 | 410 => {
                        format!("El canal '{channel_name}' no está en vivo en este momento.")
                    }
                    code => format!(
                        "No se pudo cargar el video de '{channel_name}' (error HTTP {code})."
                    ),
                }
            } else if e.is_timeout() {
                format!("Se agotó el tiempo de espera cargando el stream de '{channel_name}'.")
            } else {
                format!("Error de red al cargar el stream de '{channel_name}'.")
            }
        }
        _ => friendly_kick_error(err, channel_name),
    }
}

fn friendly_player_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("mpv") && (lower.contains("not found") || lower.contains("no encontrado")) {
        "No se encontró el motor de video (mpv). Volvé a abrir la app.".into()
    } else {
        "No se pudo iniciar el reproductor de video. Probá de nuevo.".into()
    }
}

fn last_whitespace_token(input: &str) -> Option<(usize, &str)> {
    if input.is_empty() || input.chars().last().is_some_and(|c| c.is_whitespace()) {
        return None;
    }
    let start = input
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    let token = &input[start..];
    if token.is_empty() {
        None
    } else {
        Some((start, token))
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn decode_preview_thumbnail(raw: &[u8], target_w: u32, target_h: u32) -> Option<ColorImage> {
    let img = image::load_from_memory(raw).ok()?;
    let resized = img
        .resize_to_fill(target_w, target_h, image::imageops::FilterType::Triangle)
        .into_rgba8();
    let (w, h) = resized.dimensions();
    Some(ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        resized.as_raw(),
    ))
}

fn open_external_url(url: &str) {
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("rundll32");
        cmd.args(["url.dll,FileProtocolHandler", url]);
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
        let _ = cmd.spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

fn format_uptime(started_at_unix: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let elapsed = now.saturating_sub(started_at_unix);
    let h = elapsed / 3600;
    let m = (elapsed % 3600) / 60;
    let s = elapsed % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

async fn fetch_bytes_with_curl_fallback(http: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    if let Ok(resp) = http
        .get(url)
        .header("Cache-Control", "no-cache")
        .send()
        .await
        && resp.status().is_success()
        && let Ok(bytes) = resp.bytes().await
        && !bytes.is_empty()
    {
        return Some(bytes.to_vec());
    }

    let curl_bin = if cfg!(windows) { "curl.exe" } else { "curl" };
    let mut cmd = tokio::process::Command::new(curl_bin);
    cmd.args([
        "-sSL",
        "--max-time",
        "8",
        "-H",
        "Cache-Control: no-cache",
        "-A",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        url,
    ]);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let output = cmd.output().await.ok()?;
    if output.status.success() && output.stdout.len() > 256 {
        Some(output.stdout)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly_errors_are_clear_spanish_without_raw_urls() {
        let offline = friendly_kick_error(&KickError::Offline("prodkax".into()), "prodkax");
        assert!(offline.contains("no está en vivo"));
        assert!(!offline.contains("http"));

        let invalid = friendly_kick_error(&KickError::InvalidChannel("???".into()), "???");
        assert!(invalid.contains("no es válido"));

        let cf = friendly_kick_error(&KickError::CloudflareBlocked("403".into()), "x");
        assert!(cf.contains("Cloudflare"));
    }

    #[test]
    fn truncates_unicode_safely() {
        assert_eq!(truncate_chars("hola", 10), "hola");
        assert_eq!(truncate_chars("café🔥stream", 5), "café🔥...");
    }

    #[test]
    fn parse_hex_color_handles_multibyte_utf8_without_panic() {
        assert_eq!(theme::parse_hex_color(Some("你好")), theme::SPECTRAL_CYAN);
        assert_eq!(theme::parse_hex_color(Some("ééé")), theme::SPECTRAL_CYAN);
        assert_eq!(
            theme::parse_hex_color(Some("#00CCF0")),
            Color32::from_rgb(0x00, 0xCC, 0xF0)
        );
    }

    #[test]
    fn last_whitespace_token_handles_multibyte_unicode_spaces() {
        // Non-breaking space (2 bytes) + ideographic space (3 bytes)
        let s = "hola\u{00A0}pepe";
        assert_eq!(last_whitespace_token(s), Some((6, "pepe")));
        let s2 = "hola\u{3000}:cat";
        assert_eq!(last_whitespace_token(s2), Some((7, ":cat")));
        assert_eq!(last_whitespace_token("hola\u{00A0}"), None);
    }
}
