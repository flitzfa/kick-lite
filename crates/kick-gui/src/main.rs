#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod embed;
mod emotes;
mod telemetry;
mod theme;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iced::keyboard::{self, Key, key::Named};
use iced::mouse::{self, ScrollDelta};
use iced::widget::{
    Column, Row, Space, button, canvas, checkbox, column, container, horizontal_rule, image,
    mouse_area, pick_list, row, scrollable, slider, stack, text, text_input,
};
use iced::{
    Alignment, Element, Event, Length, Size, Subscription, Task, Theme, clipboard, window,
};
use kick_api::oauth::{
    OAUTH_REDIRECT_URI, OAuthError, OAuthTokens, refresh_access_token, run_oauth_login,
    send_chat_message,
};
use kick_api::{ChannelInfo, KickClient, StreamQuality, normalize_slug, select_quality};
use kick_chat::{
    ChatEvent, ChatMessage, ChatSegment, EmoteInfo, EmoteSet, parse_message_segments,
    spawn_chat_listener,
};
use player::{LowRamProfile, MpvIpc, MpvPlayer, RamMonitor, RamSnapshot};
use raw_window_handle::RawWindowHandle;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;

use crate::config::AppConfig;
use crate::embed::EmbeddedVideoHost;
use crate::emotes::{CachedEmote, decode_emote};
use crate::telemetry::ScopeCanvas;

const QUALITY_PRESETS: &[&str] = &["best", "1080p", "720p", "480p", "360p", "worst"];
const CACHE_PRESETS: &[u32] = &[4, 8, 12, 20];
const MAX_CHAT_MESSAGES: usize = 150;
const MAX_CACHED_EMOTES: usize = 120;

const TOP_BAR_HEIGHT: f32 = 56.0;
const BOTTOM_BAR_HEIGHT: f32 = 96.0;
const MINI_BAR_HEIGHT: f32 = 44.0;
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

#[derive(Debug, Clone, Copy)]
struct LayoutMetrics {
    is_mini: bool,
    top_bar_h: f32,
    bottom_bar_h: f32,
    sidebar_w: f32,
    compact_top: bool,
    left_stage_w: f32,
}

fn load_app_icon() -> Option<window::Icon> {
    let img = ::image::load_from_memory(APP_ICON_PNG).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    window::icon::from_rgba(img.into_raw(), w, h).ok()
}

pub fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .without_time()
        .init();

    iced::application("Kick Lite", KickApp::update, KickApp::view)
        .default_font(theme::FONT_UI)
        .subscription(KickApp::subscription)
        .theme(KickApp::theme)
        .window(window::Settings {
            size: Size::new(1280.0, 740.0),
            min_size: Some(Size::new(360.0, 240.0)),
            icon: load_app_icon(),
            ..Default::default()
        })
        .run_with(KickApp::new)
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

#[derive(Debug, Clone)]
struct ChannelPreview {
    info: ChannelInfo,
    thumbnail: Option<image::Handle>,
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
    color: iced::Color,
    segments: Vec<ChatSegment>,
}

struct KickApp {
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
    window_id: Option<window::Id>,
    window_size: Size,
    scale_factor: f32,
    fullscreen: bool,
    last_video_click: Option<Instant>,
    sidebar_open: bool,
    sidebar_tab: SidebarTab,
    ram_monitor: RamMonitor,
    ram_snapshot: RamSnapshot,
    paused: bool,
    muted: bool,
    volume: f64,
    video_zoom: f64,
    ctrl_pressed: bool,
    video_hovered: bool,
    sidebar_hovered: bool,
    // Chat + 7TV state
    chat_rx: Option<mpsc::UnboundedReceiver<ChatEvent>>,
    chat_task: Option<JoinHandle<()>>,
    chat_connected: bool,
    chat_status: String,
    chat_messages: VecDeque<RenderedChatMessage>,
    chat_scroll_id: scrollable::Id,
    chat_autoscroll: bool,
    emote_set: EmoteSet,
    emote_cache: HashMap<String, CachedEmote>,
    emote_order: VecDeque<String>,
    emote_inflight: HashSet<String>,
    has_animated_emotes: bool,
    anim_start: Instant,
    anim_elapsed_ms: u64,
    anim_frame: u64,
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
    // Live channel previews (favorites + history thumbnails)
    channel_previews: HashMap<String, ChannelPreview>,
    previews_loading: bool,
    // One-time followed channels import (never persisted to disk)
    import_token_input: String,
    import_bulk_input: String,
    import_in_progress: bool,
    import_status: Option<String>,
}

#[derive(Debug, Clone)]
enum Message {
    WindowOpened(window::Id, Size),
    WindowResized(window::Id, Size),
    ScaleFactorChanged(f32),
    NativeWindowReady(Option<isize>),
    ChannelInputChanged(String),
    LaunchChannel(String),
    StreamLoaded(Result<(ActiveStream, EmoteSet), String>),
    SwitchQuality(usize),
    TogglePause,
    ToggleMute,
    VideoClicked,
    ToggleFullscreen,
    ExitFullscreen,
    ModifiersChanged(keyboard::Modifiers),
    VideoHovered(bool),
    SidebarHovered(bool),
    MouseWheel(f32),
    ResetZoom,
    RefreshMetadataTick,
    MetadataRefreshed(ChannelInfo),
    ToggleSidebar,
    SelectSidebarTab(SidebarTab),
    VolumeChanged(f64),
    StopPlayback,
    PlaybackStopped,
    AddFavoriteCurrent,
    AddFavoriteSlug(String),
    RemoveFavorite(String),
    ClearHistory,
    ImportTokenChanged(String),
    ImportBulkChanged(String),
    RunImportFollowed,
    RunImportBulk,
    FollowedImported(Result<Vec<String>, String>),
    RefreshPreviewsTick,
    PreviewLoaded(String, ChannelInfo, Option<(u32, u32, Vec<u8>)>),
    ToggleEmotePicker,
    SelectEmotePickerTab(EmotePickerTab),
    EmotePickerQueryChanged(String),
    EmotePickerPrevPage,
    EmotePickerNextPage,
    InsertEmote(String),
    SetDefaultQuality(String),
    SetCacheLimit(u32),
    ToggleLowLatency(bool),
    ToggleNoOsc(bool),
    ToggleAudioOnly(bool),
    SyncLiveEdge,
    ReconnectChat,
    ToggleChatAutoscroll(bool),
    ClearChat,
    ClientIdChanged(String),
    ClientSecretChanged(String),
    CopyRedirectUri,
    OpenExternalUrl(String),
    ToggleOAuthSetup,
    ToggleAdvancedImport,
    StartOAuthLogin,
    OAuthFinished(Result<OAuthTokens, String>),
    LogoutOAuth,
    ChatInputChanged(String),
    SendChatMessage,
    ChatMessageSent(Result<Option<OAuthTokens>, String>, String),
    EmoteFetched(String, Option<CachedEmote>),
    ChatTick,
    AnimTick,
    RamTick,
    NoOp,
}

impl KickApp {
    fn new() -> (Self, Task<Message>) {
        let config = AppConfig::load();
        let client = KickClient::new().expect("failed to initialize HTTP client");
        let http_emotes = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .pool_max_idle_per_host(2)
            .build()
            .expect("failed to initialize emote HTTP client");
        let mut ram_monitor = RamMonitor::new(None);
        let ram_snapshot = ram_monitor.sample();

        let saved_volume = config.last_volume.clamp(0.0, 100.0);

        (
            Self {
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
                video_host: None,
                window_id: None,
                window_size: Size::new(1280.0, 740.0),
                scale_factor: 1.0,
                fullscreen: false,
                last_video_click: None,
                sidebar_open: true,
                sidebar_tab: match std::env::var("KICK_LITE_START_TAB").ok().as_deref() {
                    Some("sys") => SidebarTab::Settings,
                    Some("favs") => SidebarTab::Favorites,
                    _ => SidebarTab::Chat,
                },
                ram_monitor,
                ram_snapshot,
                paused: false,
                muted: false,
                volume: saved_volume,
                video_zoom: 0.0,
                ctrl_pressed: false,
                video_hovered: false,
                sidebar_hovered: false,
                chat_rx: None,
                chat_task: None,
                chat_connected: false,
                chat_status: "Sin chat".into(),
                chat_messages: VecDeque::with_capacity(MAX_CHAT_MESSAGES),
                chat_scroll_id: scrollable::Id::unique(),
                chat_autoscroll: true,
                emote_set: EmoteSet::default(),
                emote_cache: HashMap::new(),
                emote_order: VecDeque::with_capacity(MAX_CACHED_EMOTES),
                emote_inflight: HashSet::new(),
                has_animated_emotes: false,
                anim_start: Instant::now(),
                anim_elapsed_ms: 0,
                anim_frame: 0,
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
                channel_previews: HashMap::new(),
                previews_loading: false,
                import_token_input: String::new(),
                import_bulk_input: String::new(),
                import_in_progress: false,
                import_status: None,
            },
            Task::batch([
                Task::perform(
                    async {
                        let _ =
                            tokio::task::spawn_blocking(player::profile::detect_mpv_binary).await;
                    },
                    |_| Message::NoOp,
                ),
                Task::done(Message::RefreshPreviewsTick),
            ]),
        )
    }

    fn theme(&self) -> Theme {
        theme::app_theme()
    }

    fn subscription(&self) -> Subscription<Message> {
        let win_events = iced::event::listen_with(|event, _status, id| match event {
            Event::Window(window::Event::Opened { size, .. }) => {
                Some(Message::WindowOpened(id, size))
            }
            Event::Window(window::Event::Resized(size)) => Some(Message::WindowResized(id, size)),
            Event::Keyboard(keyboard::Event::ModifiersChanged(mods)) => {
                Some(Message::ModifiersChanged(mods))
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            }) => Some(Message::ExitFullscreen),
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(Named::F11),
                ..
            }) => Some(Message::ToggleFullscreen),
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Character(ref c),
                modifiers,
                ..
            }) if modifiers.control() && c.as_str() == "0" => Some(Message::ResetZoom),
            _ => None,
        });

        let mut subs = vec![
            win_events,
            iced::time::every(Duration::from_millis(2500)).map(|_| Message::RamTick),
            // Refresh favorite & history live thumbnails every 10 minutes
            iced::time::every(Duration::from_secs(600)).map(|_| Message::RefreshPreviewsTick),
        ];

        // Only intercept mouse wheel when hovering over an active video (or in fullscreen).
        // Zero per-pixel CursorMoved overhead and zero interference with FAVS/SYS/CHAT scrolling!
        if self.active.is_some() && (self.fullscreen || self.video_hovered) {
            let wheel_events = iced::event::listen_with(|event, _status, _id| match event {
                Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                    let dy = match delta {
                        ScrollDelta::Lines { y, .. } => y,
                        ScrollDelta::Pixels { y, .. } => y / 40.0,
                    };
                    if dy.abs() > 0.01 {
                        Some(Message::MouseWheel(dy))
                    } else {
                        None
                    }
                }
                _ => None,
            });
            subs.push(wheel_events);
        }

        if self.active.is_some() {
            subs.push(
                iced::time::every(Duration::from_secs(300)).map(|_| Message::RefreshMetadataTick),
            );
        }

        if self.chat_rx.is_some() {
            subs.push(iced::time::every(Duration::from_millis(110)).map(|_| Message::ChatTick));
        }

        if !self.fullscreen {
            let m = self.layout_metrics();
            let scope_visible = self.loading
                || self.active.is_none()
                || self.active.as_ref().is_some_and(|a| a.audio_only);
            let browsing_sidebar =
                self.sidebar_hovered && self.sidebar_tab != SidebarTab::Chat;
            let tick_ms = if scope_visible {
                if browsing_sidebar {
                    // Yield CPU while browsing/scrolling FAVS or SYS so scrolling stays 100% fluid.
                    250
                } else {
                    // Smooth ~25 FPS on the compact 116px banner.
                    40
                }
            } else if m.is_mini {
                350
            } else if self.has_animated_emotes
                && m.sidebar_w > 0.0
                && self.sidebar_tab == SidebarTab::Chat
            {
                80
            } else {
                250
            };
            subs.push(
                iced::time::every(Duration::from_millis(tick_ms)).map(|_| Message::AnimTick),
            );
        }

        Subscription::batch(subs)
    }

    /// Single source of truth for responsive breakpoints shared by `view()` and `sync_video_bounds()`.
    fn layout_metrics(&self) -> LayoutMetrics {
        let w = self.window_size.width.max(360.0);
        let h = self.window_size.height.max(240.0);

        if self.fullscreen {
            return LayoutMetrics {
                is_mini: false,
                top_bar_h: 0.0,
                bottom_bar_h: 0.0,
                sidebar_w: 0.0,
                compact_top: true,
                left_stage_w: w,
            };
        }

        let has_stream = self.active.is_some();
        let is_mini = has_stream && (w < 680.0 || h < 420.0);

        if is_mini {
            return LayoutMetrics {
                is_mini: true,
                top_bar_h: 0.0,
                bottom_bar_h: MINI_BAR_HEIGHT,
                sidebar_w: 0.0,
                compact_top: true,
                left_stage_w: w,
            };
        }

        let show_sidebar = self.sidebar_open && (!has_stream || w >= 860.0) && w >= 680.0;
        let sidebar_w = if !show_sidebar {
            0.0
        } else if w < 1160.0 {
            300.0
        } else {
            350.0
        };

        LayoutMetrics {
            is_mini: false,
            top_bar_h: TOP_BAR_HEIGHT,
            bottom_bar_h: if has_stream { BOTTOM_BAR_HEIGHT } else { 0.0 },
            sidebar_w,
            compact_top: w < 1040.0,
            left_stage_w: (w - sidebar_w).max(200.0),
        }
    }

    fn sync_video_bounds(&self) {
        let Some(host) = &self.video_host else { return };
        let sf = self.scale_factor.max(0.5);
        let m = self.layout_metrics();

        let logical_w = m.left_stage_w.max(1.0);
        let logical_h = (self.window_size.height - m.top_bar_h - m.bottom_bar_h).max(1.0);

        let x = 0;
        let y = (m.top_bar_h * sf).round() as i32;
        let w = (logical_w * sf).round() as i32;
        let h = (logical_h * sf).round() as i32;
        host.set_bounds(x, y, w, h);
    }

    fn reset_chat_state(&mut self) {
        self.disconnect_chat();
        self.chat_messages.clear();
        self.emote_set = EmoteSet::default();
        self.emote_picker_open = false;
        self.chat_send_error = None;
    }

    fn disconnect_chat(&mut self) {
        if let Some(handle) = self.chat_task.take() {
            handle.abort();
        }
        self.chat_rx = None;
        self.chat_connected = false;
        self.chat_status = "Sin chat".into();
    }

    fn connect_chat(&mut self, channel_id: Option<u64>, chatroom_id: u64) {
        self.disconnect_chat();
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = spawn_chat_listener(channel_id, chatroom_id, tx);
        self.chat_rx = Some(rx);
        self.chat_task = Some(handle);
        self.chat_status = "Conectando...".into();
    }

    fn queue_emote_downloads(&mut self, segments: &[ChatSegment]) -> Vec<Task<Message>> {
        let mut tasks = Vec::new();
        for seg in segments {
            if let ChatSegment::Emote {
                key,
                url,
                animated,
                ..
            } = seg
            {
                if let Some(t) = self.spawn_emote_fetch(key, url, *animated) {
                    tasks.push(t);
                }
            }
        }
        tasks
    }

    fn queue_emote_info_downloads(&mut self, items: &[EmoteInfo]) -> Vec<Task<Message>> {
        let mut tasks = Vec::new();
        for item in items {
            if let Some(t) = self.spawn_emote_fetch(&item.key, &item.url, item.animated) {
                tasks.push(t);
            }
        }
        tasks
    }

    fn spawn_emote_fetch(
        &mut self,
        key: &str,
        url: &str,
        animated: bool,
    ) -> Option<Task<Message>> {
        if self.emote_cache.contains_key(key) || self.emote_inflight.contains(key) {
            return None;
        }
        self.emote_inflight.insert(key.to_string());
        let key_owned = key.to_string();
        let url_owned = url.to_string();
        let http = self.http_emotes.clone();
        Some(Task::perform(
            async move {
                let bytes = match http.get(&url_owned).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        resp.bytes().await.ok().map(|b| b.to_vec())
                    }
                    _ => None,
                };
                let decoded = match bytes {
                    Some(raw) => {
                        tokio::task::spawn_blocking(move || decode_emote(raw, animated))
                            .await
                            .ok()
                            .flatten()
                    }
                    None => None,
                };
                (key_owned, decoded)
            },
            |(k, e)| Message::EmoteFetched(k, e),
        ))
    }

    fn picker_page_items(&self) -> (Vec<EmoteInfo>, usize, usize) {
        const PAGE_SIZE: usize = 35;
        let (items, total) = match self.emote_picker_tab {
            EmotePickerTab::SevenTv => {
                self.emote_set
                    .list_7tv_page(&self.emote_picker_query, self.emote_picker_page, PAGE_SIZE)
            }
            EmotePickerTab::Kick => {
                self.emote_set
                    .list_kick_page(&self.emote_picker_query, self.emote_picker_page, PAGE_SIZE)
            }
        };
        let total_pages = total.div_ceil(PAGE_SIZE).max(1);
        (items, total, total_pages)
    }

    fn refresh_picker_emote_thumbs(&mut self) -> Task<Message> {
        if !self.emote_picker_open {
            return Task::none();
        }
        let (items, _, _) = self.picker_page_items();
        Task::batch(self.queue_emote_info_downloads(&items))
    }

    fn push_chat_message(&mut self, msg: ChatMessage) -> Vec<Task<Message>> {
        let segments = parse_message_segments(&msg.content, &self.emote_set);
        let tasks = self.queue_emote_downloads(&segments);

        if self.chat_messages.len() >= MAX_CHAT_MESSAGES {
            self.chat_messages.pop_front();
        }
        self.chat_messages.push_back(RenderedChatMessage {
            sender: msg.sender,
            color: theme::parse_hex_color(msg.color.as_deref()),
            segments,
        });

        tasks
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowOpened(id, size) => {
                self.window_id = Some(id);
                self.window_size = size;
                let get_scale = window::get_scale_factor(id).map(Message::ScaleFactorChanged);
                let get_hwnd = window::run_with_handle(id, |handle| match handle.as_raw() {
                    RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
                    _ => None,
                })
                .map(Message::NativeWindowReady);
                Task::batch([get_scale, get_hwnd])
            }
            Message::WindowResized(id, size) => {
                self.window_size = size;
                self.sync_video_bounds();
                window::get_scale_factor(id).map(Message::ScaleFactorChanged)
            }
            Message::ScaleFactorChanged(sf) => {
                self.scale_factor = sf;
                self.sync_video_bounds();
                Task::none()
            }
            Message::NativeWindowReady(maybe_hwnd) => {
                if self.video_host.is_none()
                    && let Some(parent_hwnd) = maybe_hwnd
                {
                    self.video_host = EmbeddedVideoHost::create(parent_hwnd);
                    self.sync_video_bounds();
                }
                Task::none()
            }
            Message::ChannelInputChanged(val) => {
                self.channel_input = val;
                Task::none()
            }
            Message::LaunchChannel(raw_input) => {
                let target = raw_input.trim().to_string();
                if target.is_empty() || self.loading {
                    return Task::none();
                }

                self.channel_input = target.clone();
                self.loading = true;
                self.loading_target = Some(target.clone());
                self.error_message = None;
                self.status_message = Some(format!("Cargando '{target}' y 7TV..."));
                self.sidebar_tab = SidebarTab::Chat;
                self.reset_chat_state();
                self.chat_status = "Conectando...".into();

                if let Some(host) = &self.video_host {
                    host.set_visible(false);
                }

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

                Task::perform(
                    async move {
                        if let Some(mut old) = handle.lock().await.take() {
                            old.stop().await;
                        }

                        let info = client
                            .resolve_channel(&target)
                            .await
                            .map_err(|e| e.to_string())?;

                        let playback_url = info
                            .playback_url
                            .as_deref()
                            .ok_or_else(|| format!("El canal '{}' está offline.", info.slug))?;

                        let (qualities_res, emote_set) = tokio::join!(
                            client.fetch_qualities(playback_url),
                            EmoteSet::fetch_for_channel(&info.slug, info.user_id),
                        );

                        let qualities = qualities_res.map_err(|e| e.to_string())?;
                        let selected = select_quality(&qualities, &quality_pref)
                            .ok_or_else(|| "No se encontraron calidades HLS.".to_string())?;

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
                            .map_err(|e| e.to_string())?;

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
                    },
                    Message::StreamLoaded,
                )
            }
            Message::StreamLoaded(result) => {
                self.loading = false;
                self.loading_target = None;
                match result {
                    Ok((stream, emote_set)) => {
                        self.ram_monitor.set_player_pid(stream.pid);
                        self.ram_snapshot = self.ram_monitor.sample();
                        self.config.record_recent(&stream.info.slug);
                        self.emote_set = emote_set;
                        self.emote_picker_open = false;
                        self.chat_messages.clear();

                        let audio_only = stream.audio_only;
                        let channel_id = stream.info.channel_id;
                        let chatroom_id = stream.info.chatroom_id;

                        self.status_message = None;
                        self.error_message = None;
                        self.paused = false;
                        self.muted = false;
                        self.video_zoom = 0.0;
                        self.active = Some(stream);

                        if let Some(host) = &self.video_host {
                            self.sync_video_bounds();
                            host.set_visible(!audio_only);
                        }

                        if let Some(chatroom_id) = chatroom_id {
                            self.connect_chat(channel_id, chatroom_id);
                        } else {
                            self.disconnect_chat();
                            self.chat_status = "Chat no disponible".into();
                        }
                    }
                    Err(err) => {
                        self.ram_monitor.set_player_pid(None);
                        if let Some(host) = &self.video_host {
                            host.set_visible(false);
                        }
                        self.active = None;
                        self.status_message = None;
                        self.error_message = Some(err);
                    }
                }
                Task::none()
            }
            Message::SwitchQuality(idx) => {
                let Some(active) = &mut self.active else {
                    return Task::none();
                };
                let Some(quality) = active.qualities.get(idx) else {
                    return Task::none();
                };
                active.selected_quality_idx = idx;
                self.paused = false;
                let handle = Arc::clone(&self.player_handle);
                let url = quality.url.clone();

                Task::perform(
                    async move {
                        if let Some(mpv) = handle.lock().await.as_ref() {
                            let _ = mpv.switch_url(&url).await;
                            let _ = mpv.ipc().set_pause(false).await;
                        }
                    },
                    |_| Message::NoOp,
                )
            }
            Message::TogglePause => {
                let Some(active) = &self.active else {
                    return Task::none();
                };
                let resuming = self.paused;
                self.paused = !self.paused;
                let handle = Arc::clone(&self.player_handle);
                let live_url = active
                    .qualities
                    .get(active.selected_quality_idx)
                    .map(|q| q.url.clone())
                    .or_else(|| active.info.playback_url.clone());

                Task::perform(
                    async move {
                        if let Some(mpv) = handle.lock().await.as_ref() {
                            if resuming && mpv.lhls_proxy().is_some() {
                                // Resuming an LHLS live stream: snap right back to the live edge.
                                if let Some(url) = live_url {
                                    let _ = mpv.switch_url(&url).await;
                                }
                                let _ = mpv.ipc().set_pause(false).await;
                            } else {
                                let _ = mpv.ipc().set_pause(!resuming).await;
                            }
                        }
                    },
                    |_| Message::NoOp,
                )
            }
            Message::ToggleMute => {
                let Some(active) = &self.active else {
                    return Task::none();
                };
                self.muted = !self.muted;
                let ipc_path = active.ipc_path.clone();
                Task::perform(
                    async move {
                        let _ = MpvIpc::new(ipc_path).toggle_mute().await;
                    },
                    |_| Message::NoOp,
                )
            }
            Message::VideoClicked => {
                let now = Instant::now();
                let is_double = self
                    .last_video_click
                    .is_some_and(|prev| now.duration_since(prev) <= Duration::from_millis(380));
                if is_double {
                    self.last_video_click = None;
                    return self.update(Message::ToggleFullscreen);
                }
                self.last_video_click = Some(now);
                Task::none()
            }
            Message::ToggleFullscreen => {
                if self.active.is_none() && !self.fullscreen {
                    return Task::none();
                }
                self.fullscreen = !self.fullscreen;
                self.sync_video_bounds();
                if let Some(id) = self.window_id {
                    let mode = if self.fullscreen {
                        window::Mode::Fullscreen
                    } else {
                        window::Mode::Windowed
                    };
                    window::change_mode(id, mode)
                } else {
                    Task::none()
                }
            }
            Message::ExitFullscreen => {
                if !self.fullscreen {
                    return Task::none();
                }
                self.fullscreen = false;
                self.sync_video_bounds();
                if let Some(id) = self.window_id {
                    window::change_mode(id, window::Mode::Windowed)
                } else {
                    Task::none()
                }
            }
            Message::ModifiersChanged(mods) => {
                self.ctrl_pressed = mods.control();
                Task::none()
            }
            Message::VideoHovered(hovered) => {
                self.video_hovered = hovered;
                Task::none()
            }
            Message::SidebarHovered(hovered) => {
                self.sidebar_hovered = hovered;
                Task::none()
            }
            Message::MouseWheel(dy) => {
                let Some(active) = &self.active else {
                    return Task::none();
                };
                if !self.fullscreen && !self.video_hovered {
                    return Task::none();
                }
                let ipc_path = active.ipc_path.clone();
                let step = if dy > 0.0 { 1.0 } else { -1.0 };

                if self.ctrl_pressed {
                    self.video_zoom = (self.video_zoom + step * 0.1).clamp(-0.5, 2.5);
                    let zoom = self.video_zoom;
                    Task::perform(
                        async move {
                            let _ = MpvIpc::new(ipc_path).set_video_zoom(zoom).await;
                        },
                        |_| Message::NoOp,
                    )
                } else {
                    self.volume = (self.volume + step * 5.0).clamp(0.0, 100.0);
                    self.config.last_volume = self.volume;
                    self.config.save();
                    let vol = self.volume;
                    Task::perform(
                        async move {
                            let _ = MpvIpc::new(ipc_path).set_volume(vol).await;
                        },
                        |_| Message::NoOp,
                    )
                }
            }
            Message::ResetZoom => {
                let Some(active) = &self.active else {
                    return Task::none();
                };
                self.video_zoom = 0.0;
                let ipc_path = active.ipc_path.clone();
                Task::perform(
                    async move {
                        let _ = MpvIpc::new(ipc_path).set_video_zoom(0.0).await;
                    },
                    |_| Message::NoOp,
                )
            }
            Message::RefreshMetadataTick => {
                let Some(active) = &self.active else {
                    return Task::none();
                };
                if active.info.slug == "direct" {
                    return Task::none();
                }
                let slug = active.info.slug.clone();
                let client = self.client.clone();
                Task::perform(
                    async move { client.resolve_channel(&slug).await.ok() },
                    |opt| match opt {
                        Some(info) => Message::MetadataRefreshed(info),
                        None => Message::NoOp,
                    },
                )
            }
            Message::MetadataRefreshed(fresh) => {
                if let Some(active) = &mut self.active
                    && active.info.slug == fresh.slug
                {
                    active.info.title = fresh.title.or(active.info.title.take());
                    active.info.category = fresh.category.or(active.info.category.take());
                    active.info.viewers = fresh.viewers.or(active.info.viewers);
                    active.info.started_at_unix =
                        fresh.started_at_unix.or(active.info.started_at_unix);
                    active.info.is_live = fresh.is_live;
                }
                Task::none()
            }
            Message::ToggleSidebar => {
                self.sidebar_open = !self.sidebar_open;
                self.sync_video_bounds();
                Task::none()
            }
            Message::SelectSidebarTab(tab) => {
                self.sidebar_tab = tab;
                Task::none()
            }
            Message::VolumeChanged(val) => {
                self.volume = val.clamp(0.0, 100.0);
                self.config.last_volume = self.volume;
                self.config.save();
                let Some(active) = &self.active else {
                    return Task::none();
                };
                let ipc_path = active.ipc_path.clone();
                let vol = self.volume;
                Task::perform(
                    async move {
                        let _ = MpvIpc::new(ipc_path).set_volume(vol).await;
                    },
                    |_| Message::NoOp,
                )
            }
            Message::StopPlayback => {
                self.loading = false;
                self.loading_target = None;
                self.video_hovered = false;
                self.reset_chat_state();
                if let Some(host) = &self.video_host {
                    host.set_visible(false);
                }
                let handle = Arc::clone(&self.player_handle);
                Task::perform(
                    async move {
                        if let Some(mut mpv) = handle.lock().await.take() {
                            mpv.stop().await;
                        }
                    },
                    |_| Message::PlaybackStopped,
                )
            }
            Message::PlaybackStopped => {
                self.active = None;
                self.ram_monitor.set_player_pid(None);
                self.ram_snapshot = self.ram_monitor.sample();
                self.status_message = Some("Reproducción detenida.".into());
                Task::none()
            }
            Message::AddFavoriteCurrent => {
                let candidate = if !self.channel_input.trim().is_empty() {
                    self.channel_input.clone()
                } else if let Some(active) = &self.active {
                    active.info.slug.clone()
                } else {
                    return Task::none();
                };

                if let Ok(slug) = normalize_slug(&candidate)
                    && self.config.add_favorite(&slug)
                {
                    self.status_message = Some(format!("'{slug}' guardado en favoritos."));
                    return Task::done(Message::RefreshPreviewsTick);
                }
                Task::none()
            }
            Message::AddFavoriteSlug(slug) => {
                if self.config.add_favorite(&slug) {
                    self.status_message = Some(format!("'{slug}' guardado en favoritos."));
                }
                Task::none()
            }
            Message::RemoveFavorite(slug) => {
                self.config.remove_favorite(&slug);
                Task::none()
            }
            Message::ClearHistory => {
                self.config.clear_recent();
                Task::none()
            }
            Message::ImportTokenChanged(val) => {
                self.import_token_input = val;
                Task::none()
            }
            Message::ImportBulkChanged(val) => {
                self.import_bulk_input = val;
                Task::none()
            }
            Message::RunImportFollowed => {
                if self.import_in_progress || self.import_token_input.trim().is_empty() {
                    return Task::none();
                }
                self.import_in_progress = true;
                self.import_status = Some("Importando canales seguidos desde Kick...".into());
                let token = self.import_token_input.clone();
                let client = self.client.clone();
                Task::perform(
                    async move {
                        client
                            .fetch_followed_channels(&token)
                            .await
                            .map_err(|e| e.to_string())
                    },
                    Message::FollowedImported,
                )
            }
            Message::RunImportBulk => {
                let raw = self.import_bulk_input.clone();
                let mut added = 0usize;
                for token in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
                    let clean = token.trim().trim_start_matches('@').trim_end_matches('/');
                    if clean.is_empty() {
                        continue;
                    }
                    if let Ok(slug) = normalize_slug(clean)
                        && self.config.add_favorite(&slug)
                    {
                        added += 1;
                    }
                }
                self.import_bulk_input.clear();
                self.import_status = Some(if added > 0 {
                    format!("Se agregaron {added} canal(es) nuevos a Favoritos.")
                } else {
                    "No se encontraron canales nuevos (ya estaban o el formato no es válido)."
                        .into()
                });
                if added > 0 {
                    return Task::done(Message::RefreshPreviewsTick);
                }
                Task::none()
            }
            Message::FollowedImported(res) => {
                self.import_in_progress = false;
                match res {
                    Ok(slugs) => {
                        let total = slugs.len();
                        let mut added = 0usize;
                        for slug in slugs {
                            if self.config.add_favorite(&slug) {
                                added += 1;
                            }
                        }
                        // Clear sensitive session_token from memory immediately.
                        self.import_token_input.clear();
                        self.import_status = Some(format!(
                            "Encontrados {total} seguidos ({added} nuevos agregados a FAVS)."
                        ));
                        return Task::done(Message::RefreshPreviewsTick);
                    }
                    Err(err) => {
                        self.import_status = Some(format!("Error: {err}"));
                    }
                }
                Task::none()
            }
            Message::RefreshPreviewsTick => {
                let tracked = self.config.tracked_channels();
                if tracked.is_empty() {
                    return Task::none();
                }
                self.previews_loading = true;
                let mut tasks = Vec::new();
                for slug in tracked {
                    let client = self.client.clone();
                    let http = self.http_emotes.clone();
                    tasks.push(Task::perform(
                        async move {
                            let Ok(info) = client.resolve_channel(&slug).await else {
                                return None;
                            };
                            let thumb_rgba = if info.is_live
                                && let Some(url) = info.thumbnail_url.as_deref()
                            {
                                fetch_bytes_with_curl_fallback(&http, url)
                                    .await
                                    .and_then(|raw| decode_preview_thumbnail(&raw, 244, 137))
                            } else {
                                None
                            };
                            Some((slug, info, thumb_rgba))
                        },
                        |opt| match opt {
                            Some((s, i, b)) => Message::PreviewLoaded(s, i, b),
                            None => Message::NoOp,
                        },
                    ));
                }
                Task::batch(tasks)
            }
            Message::PreviewLoaded(slug, info, thumb_rgba) => {
                self.previews_loading = false;
                let thumbnail = thumb_rgba.map(|(w, h, px)| image::Handle::from_rgba(w, h, px));
                self.channel_previews
                    .insert(slug, ChannelPreview { info, thumbnail });
                Task::none()
            }
            Message::ToggleEmotePicker => {
                self.emote_picker_open = !self.emote_picker_open;
                self.refresh_picker_emote_thumbs()
            }
            Message::SelectEmotePickerTab(tab) => {
                self.emote_picker_tab = tab;
                self.emote_picker_page = 0;
                self.refresh_picker_emote_thumbs()
            }
            Message::EmotePickerQueryChanged(q) => {
                self.emote_picker_query = q;
                self.emote_picker_page = 0;
                self.refresh_picker_emote_thumbs()
            }
            Message::EmotePickerPrevPage => {
                self.emote_picker_page = self.emote_picker_page.saturating_sub(1);
                self.refresh_picker_emote_thumbs()
            }
            Message::EmotePickerNextPage => {
                let (_, _, total_pages) = self.picker_page_items();
                if self.emote_picker_page + 1 < total_pages {
                    self.emote_picker_page += 1;
                }
                self.refresh_picker_emote_thumbs()
            }
            Message::InsertEmote(code) => {
                if !self.chat_input.is_empty() && !self.chat_input.ends_with(' ') {
                    self.chat_input.push(' ');
                }
                self.chat_input.push_str(&code);
                self.chat_input.push(' ');
                let segs = parse_message_segments(&self.chat_input, &self.emote_set);
                Task::batch(self.queue_emote_downloads(&segs))
            }
            Message::SetDefaultQuality(q) => {
                self.config.default_quality = q;
                self.config.save();
                Task::none()
            }
            Message::SetCacheLimit(mb) => {
                self.config.max_cache_mb = mb;
                self.config.save();
                Task::none()
            }
            Message::ToggleLowLatency(v) => {
                self.config.low_latency = v;
                self.config.save();
                Task::none()
            }
            Message::SyncLiveEdge => {
                let Some(active) = &self.active else {
                    return Task::none();
                };
                let Some(url) = active
                    .qualities
                    .get(active.selected_quality_idx)
                    .map(|q| q.url.clone())
                    .or_else(|| active.info.playback_url.clone())
                else {
                    return Task::none();
                };
                let handle = Arc::clone(&self.player_handle);
                self.paused = false;
                self.status_message = Some("Sincronizando al vivo...".into());
                Task::perform(
                    async move {
                        if let Some(mpv) = handle.lock().await.as_ref() {
                            let _ = mpv.switch_url(&url).await;
                            let _ = mpv.ipc().set_pause(false).await;
                        }
                    },
                    |_| Message::NoOp,
                )
            }
            Message::ReconnectChat => {
                if let Some(active) = &self.active
                    && let Some(chatroom_id) = active.info.chatroom_id
                {
                    let channel_id = active.info.channel_id;
                    self.connect_chat(channel_id, chatroom_id);
                }
                Task::none()
            }
            Message::ToggleNoOsc(val) => {
                self.config.no_osc = val;
                self.config.save();
                Task::none()
            }
            Message::ToggleAudioOnly(val) => {
                self.config.audio_only = val;
                self.config.save();
                Task::none()
            }
            Message::ToggleChatAutoscroll(val) => {
                self.chat_autoscroll = val;
                Task::none()
            }
            Message::ClearChat => {
                self.chat_messages.clear();
                Task::none()
            }
            Message::ClientIdChanged(val) => {
                self.config.kick_client_id = val;
                self.config.save();
                Task::none()
            }
            Message::ClientSecretChanged(val) => {
                self.config.kick_client_secret = val;
                self.config.save();
                Task::none()
            }
            Message::CopyRedirectUri => {
                self.redirect_copied = true;
                self.auth_status = Some("Redirect URL copiada al portapapeles.".into());
                clipboard::write(OAUTH_REDIRECT_URI.to_string())
            }
            Message::OpenExternalUrl(url) => {
                open_external_url(&url);
                Task::none()
            }
            Message::ToggleOAuthSetup => {
                self.oauth_setup_open = !self.oauth_setup_open;
                Task::none()
            }
            Message::ToggleAdvancedImport => {
                self.advanced_import_open = !self.advanced_import_open;
                Task::none()
            }
            Message::StartOAuthLogin => {
                if self.auth_in_progress {
                    return Task::none();
                }
                self.auth_in_progress = true;
                self.auth_status =
                    Some("Navegador abierto. Autorizá Kick Lite para continuar...".into());
                let cid = self.config.kick_client_id.clone();
                let csec = self.config.kick_client_secret.clone();
                Task::perform(
                    async move { run_oauth_login(&cid, &csec).await.map_err(|e| e.to_string()) },
                    Message::OAuthFinished,
                )
            }
            Message::OAuthFinished(res) => {
                self.auth_in_progress = false;
                match res {
                    Ok(tokens) => {
                        let who = tokens
                            .username
                            .clone()
                            .unwrap_or_else(|| "tu cuenta".to_string());
                        self.config.oauth_tokens = Some(tokens);
                        self.config.save();
                        self.oauth_setup_open = false;
                        self.auth_status = Some(format!("Sesión iniciada como @{who}."));
                    }
                    Err(err) => {
                        self.auth_status = Some(format!("Error: {err}"));
                    }
                }
                Task::none()
            }
            Message::LogoutOAuth => {
                self.config.oauth_tokens = None;
                self.config.save();
                self.auth_status = Some("Sesión cerrada.".into());
                Task::none()
            }
            Message::ChatInputChanged(val) => {
                self.chat_input = val;
                self.chat_send_error = None;
                let segs = parse_message_segments(&self.chat_input, &self.emote_set);
                Task::batch(self.queue_emote_downloads(&segs))
            }
            Message::SendChatMessage => {
                let raw_text = self.chat_input.trim().to_string();
                if raw_text.is_empty() || self.chat_sending {
                    return Task::none();
                }
                let text_to_send = self.emote_set.expand_for_kick_send(&raw_text);
                let Some(tokens) = self.config.oauth_tokens.clone() else {
                    self.chat_send_error = Some("Iniciá sesión en Ajustes para enviar mensajes.".into());
                    return Task::none();
                };
                let Some(broadcaster_id) = self.active.as_ref().and_then(|a| a.info.user_id) else {
                    self.chat_send_error =
                        Some("Este canal no tiene broadcaster_user_id disponible.".into());
                    return Task::none();
                };

                self.chat_sending = true;
                self.chat_send_error = None;
                self.chat_input.clear();

                let cid = self.config.kick_client_id.clone();
                let csec = self.config.kick_client_secret.clone();
                let sent_copy = raw_text;

                Task::perform(
                    async move {
                        let mut active_tokens = tokens;
                        let mut updated_tokens: Option<OAuthTokens> = None;

                        if active_tokens.is_expiring_soon()
                            && let Some(rt) = active_tokens.refresh_token.clone()
                            && let Ok(fresh) = refresh_access_token(&cid, &csec, &rt).await
                        {
                            active_tokens = fresh.clone();
                            updated_tokens = Some(fresh);
                        }

                        match send_chat_message(
                            &active_tokens.access_token,
                            broadcaster_id,
                            &text_to_send,
                        )
                        .await
                        {
                            Ok(()) => Ok(updated_tokens),
                            Err(OAuthError::Unauthorized) => {
                                let Some(rt) = active_tokens.refresh_token else {
                                    return Err("Sesión expirada. Volvé a iniciar sesión en Ajustes.".into());
                                };
                                let fresh = refresh_access_token(&cid, &csec, &rt)
                                    .await
                                    .map_err(|e| e.to_string())?;
                                send_chat_message(
                                    &fresh.access_token,
                                    broadcaster_id,
                                    &text_to_send,
                                )
                                .await
                                .map_err(|e| e.to_string())?;
                                Ok(Some(fresh))
                            }
                            Err(err) => Err(err.to_string()),
                        }
                    },
                    move |res| Message::ChatMessageSent(res, sent_copy.clone()),
                )
            }
            Message::ChatMessageSent(res, original_text) => {
                self.chat_sending = false;
                match res {
                    Ok(maybe_new_tokens) => {
                        if let Some(mut fresh) = maybe_new_tokens {
                            if fresh.username.is_none() {
                                fresh.username = self
                                    .config
                                    .oauth_tokens
                                    .as_ref()
                                    .and_then(|t| t.username.clone());
                            }
                            self.config.oauth_tokens = Some(fresh);
                            self.config.save();
                        }
                        self.chat_send_error = None;
                    }
                    Err(err) => {
                        if self.chat_input.is_empty() {
                            self.chat_input = original_text;
                        }
                        self.chat_send_error = Some(err);
                    }
                }
                Task::none()
            }
            Message::EmoteFetched(key, maybe_emote) => {
                self.emote_inflight.remove(&key);
                if let Some(emote) = maybe_emote {
                    if emote.is_animated() {
                        self.has_animated_emotes = true;
                    }
                    if self.emote_cache.len() >= MAX_CACHED_EMOTES
                        && let Some(oldest) = self.emote_order.pop_front()
                    {
                        self.emote_cache.remove(&oldest);
                    }
                    self.emote_order.push_back(key.clone());
                    self.emote_cache.insert(key, emote);
                }
                Task::none()
            }
            Message::ChatTick => {
                let mut incoming = Vec::new();
                if let Some(rx) = &mut self.chat_rx {
                    for _ in 0..60 {
                        match rx.try_recv() {
                            Ok(ev) => incoming.push(ev),
                            Err(_) => break,
                        }
                    }
                }

                if incoming.is_empty() {
                    return Task::none();
                }

                let mut tasks = Vec::new();
                let mut got_new_msg = false;

                for ev in incoming {
                    match ev {
                        ChatEvent::Connected => {
                            self.chat_connected = true;
                            self.chat_status = "En vivo".into();
                        }
                        ChatEvent::Disconnected(reason) => {
                            self.chat_connected = false;
                            self.chat_status = reason;
                        }
                        ChatEvent::Message(msg) => {
                            got_new_msg = true;
                            tasks.extend(self.push_chat_message(msg));
                        }
                    }
                }

                if got_new_msg && self.chat_autoscroll && self.sidebar_tab == SidebarTab::Chat {
                    tasks.push(scrollable::snap_to(
                        self.chat_scroll_id.clone(),
                        scrollable::RelativeOffset::END,
                    ));
                }

                Task::batch(tasks)
            }
            Message::AnimTick => {
                self.anim_elapsed_ms = self.anim_start.elapsed().as_millis() as u64;
                self.anim_frame = self.anim_frame.wrapping_add(1);
                Task::none()
            }
            Message::RamTick => {
                let mut stream_ended = false;
                if self.active.is_some()
                    && let Ok(mut guard) = self.player_handle.try_lock()
                    && let Some(mpv) = guard.as_mut()
                    && !mpv.is_running()
                {
                    *guard = None;
                    stream_ended = true;
                }
                if stream_ended {
                    self.active = None;
                    self.video_hovered = false;
                    self.reset_chat_state();
                    self.ram_monitor.set_player_pid(None);
                    if let Some(host) = &self.video_host {
                        host.set_visible(false);
                    }
                    self.status_message = Some("Stream finalizado.".into());
                }
                self.ram_snapshot = self.ram_monitor.sample();
                Task::none()
            }
            Message::NoOp => Task::none(),
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let m = self.layout_metrics();

        if self.fullscreen {
            return mouse_area(
                container(Space::with_width(Length::Fill))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(theme::video_stage_style),
            )
            .on_press(Message::VideoClicked)
            .into();
        }

        if m.is_mini {
            return self.view_left_stage(m);
        }

        let top_bar = self.view_top_bar(m);
        let left_stage = self.view_left_stage(m);

        let main_row: Element<'_, Message> = if m.sidebar_w > 0.0 {
            row![left_stage, self.view_sidebar(m.sidebar_w)]
                .height(Length::Fill)
                .width(Length::Fill)
                .into()
        } else {
            left_stage
        };

        column![top_bar, main_row]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_top_bar(&self, m: LayoutMetrics) -> Element<'_, Message> {
        let launch_target = self.channel_input.clone();

        // Live 4-byte hex micro-telemetry: quantized to 400ms steps so top bar stays idle between updates
        let step_idx = (self.anim_elapsed_ms / 400) as usize;
        let hex_bytes = [
            ((step_idx as u8).wrapping_mul(3)).wrapping_add(0x88),
            ((step_idx as u8).wrapping_mul(5)).wrapping_add(0xBF),
            ((step_idx as u8).wrapping_mul(7)).wrapping_add(0x89),
            ((step_idx as u8).wrapping_mul(11)).wrapping_add(0xC1),
        ];
        const SPECTRAL_CYCLE: &[iced::Color] = &[
            theme::SPECTRAL_CYAN,
            theme::SPECTRAL_GREEN,
            theme::SPECTRAL_YELLOW,
            theme::SPECTRAL_ORANGE,
            theme::SPECTRAL_MAGENTA,
            theme::SPECTRAL_COBALT,
            theme::SPECTRAL_RED,
        ];
        let active_byte = step_idx % 4;
        let active_color = SPECTRAL_CYCLE[step_idx % SPECTRAL_CYCLE.len()];
        let mut hex_row = Row::new().spacing(5).align_y(Alignment::Center);
        for (i, b) in hex_bytes.iter().enumerate() {
            hex_row = hex_row.push(
                text(format!("{b:02X}"))
                    .font(theme::FONT_MONO_BOLD)
                    .size(10)
                    .color(if i == active_byte {
                        active_color
                    } else {
                        theme::TEXT_MUTED
                    }),
            );
        }

        let status_led_color = if self.active.is_some() {
            theme::SPECTRAL_GREEN
        } else {
            theme::SPECTRAL_CYAN
        };

        let narrow_idle = self.window_size.width < 560.0;
        let search_w = if narrow_idle {
            135.0
        } else if m.compact_top {
            180.0
        } else {
            260.0
        };

        let mut bar_row = row![
            row![
                container(Space::new(7, 7))
                    .style(theme::signal_led_style(status_led_color, 1.0)),
                text("KICK")
                    .font(theme::FONT_MONO_BOLD)
                    .size(18)
                    .color(theme::SPECTRAL_GREEN),
                text("//")
                    .font(theme::FONT_MONO)
                    .size(16)
                    .color(theme::BORDER_TICK),
                text("LITE")
                    .font(theme::FONT_MONO_BOLD)
                    .size(18)
                    .color(theme::TEXT_PRIMARY),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            Space::with_width(if narrow_idle { 2 } else { 8 }),
            text_input("BUSCAR CANAL...", &self.channel_input)
                .font(theme::FONT_MONO)
                .on_input(Message::ChannelInputChanged)
                .on_submit(Message::LaunchChannel(launch_target.clone()))
                .padding([8, 10])
                .size(13)
                .width(Length::Fixed(search_w))
                .style(theme::hud_input),
            button(
                text(if self.loading { "SYNC..." } else { "VER" })
                    .font(theme::FONT_MONO_BOLD)
                    .size(12)
            )
            .padding([8, 12])
            .style(theme::primary_button)
            .on_press_maybe(
                (!self.loading && !self.channel_input.trim().is_empty())
                    .then(|| Message::LaunchChannel(launch_target))
            ),
        ]
        .spacing(if narrow_idle { 6 } else { 8 })
        .align_y(Alignment::Center);

        if !narrow_idle {
            bar_row = bar_row.push(
                button(text("+ FAV").font(theme::FONT_MONO_BOLD).size(11))
                    .padding([8, 10])
                    .style(theme::hud_button)
                    .on_press(Message::AddFavoriteCurrent),
            );
        }

        bar_row = bar_row.push(Space::with_width(Length::Fill));

        if !m.compact_top {
            bar_row = bar_row.push(
                container(hex_row)
                    .padding([6, 9])
                    .style(theme::telemetry_box_style),
            );
        }

        if !narrow_idle {
            bar_row = bar_row.push(
                container(
                    text(if m.compact_top {
                        format!("{:.0}M", self.ram_snapshot.total_mb)
                    } else {
                        format!(
                            "MEM {:03.0}+{:03.0}={:03.0}M",
                            self.ram_snapshot.app_mb,
                            self.ram_snapshot.player_mb,
                            self.ram_snapshot.total_mb
                        )
                    })
                    .font(theme::FONT_MONO)
                    .size(11)
                    .color(theme::TEXT_SECONDARY),
                )
                .padding([6, 10])
                .style(theme::telemetry_box_style),
            );
        }

        if self.window_size.width >= 860.0
            || (self.active.is_none() && self.window_size.width >= 680.0)
        {
            bar_row = bar_row.push(
                button(
                    text(if self.sidebar_open { "TEATRO" } else { "CHAT" })
                        .font(theme::FONT_MONO_BOLD)
                        .size(11),
                )
                .padding([8, 12])
                .style(theme::hud_button)
                .on_press(Message::ToggleSidebar),
            );
        }

        container(bar_row)
            .padding([0, 12])
            .height(Length::Fixed(m.top_bar_h))
            .width(Length::Fill)
            .align_y(Alignment::Center)
            .style(theme::bar_style)
            .into()
    }

    fn view_left_stage(&self, m: LayoutMetrics) -> Element<'_, Message> {
        let elapsed_s = self.anim_elapsed_ms as f32 / 1000.0;

        if self.loading {
            let target = self
                .loading_target
                .as_deref()
                .unwrap_or("CANAL")
                .to_uppercase();
            let dots = match (self.anim_elapsed_ms / 280) % 4 {
                0 => "",
                1 => ".",
                2 => "..",
                _ => "...",
            };
            let pulse = 0.45 + 0.55 * (elapsed_s * 5.0).sin().abs();

            let scope = canvas(ScopeCanvas {
                elapsed_s,
                audio_active: true,
            })
            .width(Length::Fill)
            .height(Length::Fixed(116.0));

            let banner = container(scope)
                .width(Length::Fill)
                .style(theme::scope_banner_style((self.anim_frame & 1) == 1));

            let card = container(
                container(
                    column![
                        row![
                            container(Space::new(8, 8))
                                .style(theme::signal_led_style(theme::SPECTRAL_CYAN, pulse)),
                            text(format!("SYNC // CONECTANDO{dots}"))
                                .font(theme::FONT_MONO_BOLD)
                                .size(11)
                                .color(theme::SPECTRAL_CYAN),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                        text(target)
                            .font(theme::FONT_MONO_BOLD)
                            .size(24)
                            .color(theme::TEXT_PRIMARY),
                        text("RESOLVIENDO STREAM LHLS + EMOTES 7TV")
                            .font(theme::FONT_MONO)
                            .size(11)
                            .color(theme::TEXT_SECONDARY),
                    ]
                    .spacing(10)
                    .align_x(Alignment::Center),
                )
                .padding([22, 34])
                .style(theme::module_card_style),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(theme::video_stage_style);

            return column![banner, card]
                .width(Length::Fill)
                .height(Length::Fill)
                .into();
        }

        if let Some(active) = &self.active {
            let video_viewport: Element<'_, Message> = if active.audio_only {
                let scope = canvas(ScopeCanvas {
                    elapsed_s,
                    audio_active: !self.paused,
                })
                .width(Length::Fill)
                .height(Length::Fill);

                let frame_num = ((elapsed_s * 60.0) as u32) % 1000;
                let hud_corners = column![
                    row![
                        text("W = LOG(Z - P(T)) - LOG(Z + P(T))")
                            .font(theme::FONT_MONO)
                            .size(10)
                            .color(theme::TEXT_MUTED),
                        Space::with_width(Length::Fill),
                        text(format!("F{frame_num:03}/999  RX // AUDIO STREAM"))
                            .font(theme::FONT_MONO)
                            .size(10)
                            .color(theme::TEXT_SECONDARY),
                    ],
                    Space::with_height(Length::Fill),
                    row![
                        text("MODE // AUDIO-ONLY")
                            .font(theme::FONT_MONO)
                            .size(10)
                            .color(theme::SPECTRAL_CYAN),
                        Space::with_width(Length::Fill),
                        text(format!("MEM {:03.0} MIB", self.ram_snapshot.total_mb))
                            .font(theme::FONT_MONO)
                            .size(10)
                            .color(theme::TEXT_MUTED),
                    ],
                ]
                .padding(16)
                .width(Length::Fill)
                .height(Length::Fill);

                let overlay = container(
                    container(
                        column![
                            text("AUDIO-ONLY // LOW RAM TELEMETRY")
                                .font(theme::FONT_MONO_BOLD)
                                .size(11)
                                .color(theme::SPECTRAL_CYAN),
                            text(active.info.username.to_uppercase())
                                .font(theme::FONT_MONO_BOLD)
                                .size(22)
                                .color(theme::TEXT_PRIMARY),
                            text("VIDEO DESACTIVADO — SEÑAL DE AUDIO ACTIVA")
                                .font(theme::FONT_MONO)
                                .size(11)
                                .color(theme::TEXT_SECONDARY),
                        ]
                        .spacing(8)
                        .align_x(Alignment::Center),
                    )
                    .padding([18, 28])
                    .style(theme::module_card_style),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center);

                mouse_area(
                    container(
                        stack![scope, hud_corners, overlay]
                            .width(Length::Fill)
                            .height(Length::Fill),
                    )
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(theme::scope_banner_style((self.anim_frame & 1) == 1)),
                )
                .on_enter(Message::VideoHovered(true))
                .on_exit(Message::VideoHovered(false))
                .into()
            } else {
                mouse_area(
                    container(Space::with_width(Length::Fill))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(theme::video_stage_style),
                )
                .on_press(Message::VideoClicked)
                .on_enter(Message::VideoHovered(true))
                .on_exit(Message::VideoHovered(false))
                .into()
            };

            let bottom_bar = self.view_bottom_bar(m);
            return column![video_viewport, bottom_bar]
                .width(Length::Fill)
                .height(Length::Fill)
                .into();
        }

        // --- Idle Home Dashboard (no empty 108px bottom bar!) ---
        // 1. Panoramic Binary Telemetry oscilloscope banner (116px tall, unobstructed waves)
        let scope = canvas(ScopeCanvas {
            elapsed_s,
            audio_active: false,
        })
        .width(Length::Fill)
        .height(Length::Fixed(116.0));

        let banner_hud = column![
            row![
                text("W = LOG(Z - P(T)) - LOG(Z + P(T))")
                    .font(theme::FONT_MONO)
                    .size(10)
                    .color(theme::TEXT_MUTED),
                Space::with_width(Length::Fill),
                text("SIG // OBSIDIAN HUD")
                    .font(theme::FONT_MONO)
                    .size(10)
                    .color(theme::TEXT_MUTED),
            ],
            Space::with_height(Length::Fill),
            column![
                text("KICK // LITE")
                    .font(theme::FONT_MONO_BOLD)
                    .size(20)
                    .color(theme::TEXT_PRIMARY),
                text("ULTRA-LOW RAM STREAM RECEIVER")
                    .font(theme::FONT_MONO)
                    .size(10)
                    .color(theme::SPECTRAL_CYAN),
            ]
            .spacing(2)
            .align_x(Alignment::Center)
            .width(Length::Fill),
            Space::with_height(Length::Fill),
        ]
        .padding([10, 16])
        .width(Length::Fill)
        .height(Length::Fixed(116.0));

        let telemetry_banner = container(
            stack![scope, banner_hud]
                .width(Length::Fill)
                .height(Length::Fixed(116.0)),
        )
        .width(Length::Fill)
        .style(theme::scope_banner_style((self.anim_frame & 1) == 1));

        // 2. Full-width live stream cards grid
        let mut body = Column::new().spacing(14).padding([16, 20]);

        if let Some(err) = &self.error_message {
            body = body.push(
                container(
                    text(err)
                        .font(theme::FONT_MONO)
                        .size(12)
                        .color(theme::SPECTRAL_RED),
                )
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::signal_badge_style(theme::SPECTRAL_RED)),
            );
        }

        let tracked = self.config.tracked_channels();
        let live_cards: Vec<&ChannelPreview> = tracked
            .iter()
            .filter_map(|slug| self.channel_previews.get(slug))
            .filter(|p| p.info.is_live)
            .collect();

        body = body.push(
            row![
                container(Space::new(6, 6))
                    .style(theme::signal_led_style(theme::SPECTRAL_GREEN, 1.0)),
                text(format!("EN VIVO AHORA ({})", live_cards.len()))
                    .font(theme::FONT_MONO_BOLD)
                    .size(12)
                    .color(theme::TEXT_PRIMARY),
                Space::with_width(Length::Fill),
                button(
                    text(if self.previews_loading {
                        "SYNC..."
                    } else {
                        "ACTUALIZAR"
                    })
                    .font(theme::FONT_MONO_BOLD)
                    .size(10)
                )
                .padding([5, 10])
                .style(theme::hud_button)
                .on_press(Message::RefreshPreviewsTick),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );

        if live_cards.is_empty() {
            let empty_msg = if tracked.is_empty() {
                "Buscá un canal arriba o importá tus seguidos desde la pestaña SYS."
            } else if self.previews_loading {
                "Consultando canales en vivo..."
            } else {
                "Ninguno de tus canales guardados está en vivo ahora."
            };
            body = body.push(
                container(
                    text(empty_msg)
                        .font(theme::FONT_MONO)
                        .size(12)
                        .color(theme::TEXT_MUTED),
                )
                .padding(20)
                .width(Length::Fill)
                .style(theme::module_card_style),
            );
        } else {
            let mut cards_row = Row::new().spacing(12);
            for preview in live_cards {
                let slug = preview.info.slug.clone();
                let thumb_widget: Element<'_, Message> = if let Some(h) = &preview.thumbnail {
                    image(h.clone())
                        .width(Length::Fixed(244.0))
                        .height(Length::Fixed(137.0))
                        .content_fit(iced::ContentFit::Cover)
                        .into()
                } else {
                    container(
                        text("LIVE // PREVIEW")
                            .font(theme::FONT_MONO)
                            .size(10)
                            .color(theme::TEXT_MUTED),
                    )
                    .width(Length::Fixed(244.0))
                    .height(Length::Fixed(137.0))
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center)
                    .style(theme::video_stage_style)
                    .into()
                };

                let viewers_lbl = preview
                    .info
                    .viewers
                    .map(|v| format!("{v}"))
                    .unwrap_or_default();
                let cat_lbl = preview
                    .info
                    .category
                    .as_deref()
                    .unwrap_or("")
                    .to_uppercase();
                let title_raw = preview.info.title.as_deref().unwrap_or("");
                let title_short: String = if title_raw.chars().count() > 34 {
                    format!("{}...", title_raw.chars().take(34).collect::<String>())
                } else {
                    title_raw.to_string()
                };

                let card_body = column![
                    thumb_widget,
                    row![
                        container(text("LIVE").font(theme::FONT_MONO_BOLD).size(9))
                            .padding([1, 5])
                            .style(theme::signal_badge_style(theme::SPECTRAL_RED)),
                        text(preview.info.username.to_uppercase())
                            .font(theme::FONT_MONO_BOLD)
                            .size(12)
                            .color(theme::TEXT_PRIMARY)
                            .width(Length::Fill),
                        text(viewers_lbl)
                            .font(theme::FONT_MONO)
                            .size(11)
                            .color(theme::SPECTRAL_CYAN),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    text(title_short)
                        .size(12)
                        .shaping(text::Shaping::Advanced)
                        .color(theme::TEXT_SECONDARY),
                    text(cat_lbl)
                        .font(theme::FONT_MONO)
                        .size(10)
                        .color(theme::SPECTRAL_GREEN),
                ]
                .spacing(5)
                .width(Length::Fixed(244.0));

                cards_row = cards_row.push(
                    button(card_body)
                        .padding(8)
                        .style(theme::hud_button)
                        .on_press(Message::LaunchChannel(slug)),
                );
            }
            body = body.push(cards_row.wrap());
        }

        // Offline / recent quick-access strip
        let offline_slugs: Vec<&String> = tracked
            .iter()
            .filter(|slug| {
                !self
                    .channel_previews
                    .get(*slug)
                    .is_some_and(|p| p.info.is_live)
            })
            .take(12)
            .collect();

        if !offline_slugs.is_empty() {
            let mut pills = Row::new().spacing(6);
            for slug in offline_slugs {
                pills = pills.push(
                    button(
                        text(slug.to_uppercase())
                            .font(theme::FONT_MONO)
                            .size(11)
                            .color(theme::TEXT_SECONDARY),
                    )
                    .padding([6, 10])
                    .style(theme::hud_button)
                    .on_press(Message::LaunchChannel(slug.clone())),
                );
            }
            body = body
                .push(Space::with_height(4))
                .push(horizontal_rule(1))
                .push(
                    text("OFFLINE / RECIENTES")
                        .font(theme::FONT_MONO_BOLD)
                        .size(11)
                        .color(theme::TEXT_MUTED),
                )
                .push(pills.wrap());
        }

        column![
            telemetry_banner,
            scrollable(body)
                .width(Length::Fill)
                .height(Length::Fill),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn view_bottom_bar(&self, m: LayoutMetrics) -> Element<'_, Message> {
        let t = self.anim_elapsed_ms as f32 / 1000.0;
        let pulse = 0.45 + 0.55 * (t * 4.0).sin().abs();

        // --- Mini Player Mode (< 680px wide or < 420px tall): single sleek 44px row ---
        if m.is_mini {
            let content: Element<'_, Message> = if let Some(active) = &self.active {
                let mut mini_row = Row::new().spacing(6).align_y(Alignment::Center);
                mini_row = mini_row.push(
                    button(container(Space::new(6, 6)).style(theme::live_led_style(pulse)))
                        .padding([5, 6])
                        .style(theme::hud_button)
                        .on_press(Message::SyncLiveEdge),
                );

                if m.left_stage_w >= 460.0 {
                    let name_upper = active.info.username.to_uppercase();
                    let short_name = if name_upper.chars().count() > 12 {
                        format!("{}..", name_upper.chars().take(12).collect::<String>())
                    } else {
                        name_upper
                    };
                    mini_row = mini_row.push(
                        text(short_name)
                            .font(theme::FONT_MONO_BOLD)
                            .size(12)
                            .color(theme::TEXT_PRIMARY),
                    );
                }

                mini_row = mini_row
                    .push(
                        button(
                            text(if self.paused { "PLAY" } else { "PAUSA" })
                                .font(theme::FONT_MONO_BOLD)
                                .size(10),
                        )
                        .padding([5, 8])
                        .style(if self.paused {
                            theme::active_hud_button
                        } else {
                            theme::hud_button
                        })
                        .on_press(Message::TogglePause),
                    )
                    .push(
                        button(
                            text(if self.muted { "UNMUTE" } else { "MUTE" })
                                .font(theme::FONT_MONO_BOLD)
                                .size(10),
                        )
                        .padding([5, 8])
                        .style(if self.muted {
                            theme::danger_button
                        } else {
                            theme::hud_button
                        })
                        .on_press(Message::ToggleMute),
                    );

                if m.left_stage_w >= 410.0 {
                    mini_row = mini_row.push(
                        text(format!("{:03}%", self.volume.round() as i32))
                            .font(theme::FONT_MONO)
                            .size(10)
                            .color(theme::TEXT_SECONDARY)
                            .width(Length::Fixed(30.0)),
                    );
                }

                let slider_w = if m.left_stage_w >= 540.0 {
                    108.0
                } else if m.left_stage_w >= 460.0 {
                    82.0
                } else {
                    64.0
                };

                mini_row = mini_row
                    .push(
                        slider(0.0..=100.0, self.volume, Message::VolumeChanged)
                            .step(2.0)
                            .width(Length::Fixed(slider_w))
                            .style(theme::hud_slider),
                    )
                    .push(Space::with_width(Length::Fill))
                    .push(
                        button(text("FULL").font(theme::FONT_MONO_BOLD).size(10))
                            .padding([5, 8])
                            .style(theme::hud_button)
                            .on_press(Message::ToggleFullscreen),
                    )
                    .push(
                        button(text("STOP").font(theme::FONT_MONO_BOLD).size(10))
                            .padding([5, 8])
                            .style(theme::danger_button)
                            .on_press(Message::StopPlayback),
                    );

                mini_row.into()
            } else {
                Space::with_width(Length::Fill).into()
            };

            return container(content)
                .padding([6, 10])
                .height(Length::Fixed(m.bottom_bar_h))
                .width(Length::Fill)
                .align_y(Alignment::Center)
                .style(theme::bar_style)
                .into();
        }

        // --- Normal / Medium / Compact Mode (96px two-row HUD bar, strictly 1-line title) ---
        let content: Element<'_, Message> = if let Some(active) = &self.active {
            let show_category = m.left_stage_w >= 760.0;
            let show_uptime = m.left_stage_w >= 640.0;
            let show_viewers = m.left_stage_w >= 540.0;

            let viewers_text = active
                .info
                .viewers
                .map(|v| format!("{v:04} VIEWERS"))
                .unwrap_or_default();
            let uptime_text = active
                .info
                .started_at_unix
                .map(format_uptime)
                .unwrap_or_default();
            let category_text = active
                .info
                .category
                .as_deref()
                .unwrap_or("")
                .to_uppercase();

            // Dynamically truncate title so Row 1 NEVER wraps onto a second line
            let mut reserved_px = 185.0 + (active.info.username.chars().count() as f32 * 9.5);
            if show_category && !category_text.is_empty() {
                reserved_px += (category_text.chars().count() as f32 * 7.2).min(170.0) + 16.0;
            }
            if show_uptime && !uptime_text.is_empty() {
                reserved_px += 102.0;
            }
            if show_viewers && !viewers_text.is_empty() {
                reserved_px += 108.0;
            }
            let max_title_chars = ((m.left_stage_w - reserved_px) / 7.8).clamp(10.0, 96.0) as usize;
            let raw_title = active
                .info
                .title
                .as_deref()
                .unwrap_or("EN VIVO")
                .replace(['\r', '\n'], " ");
            let title_display = if raw_title.chars().count() > max_title_chars {
                format!(
                    "{}...",
                    raw_title
                        .chars()
                        .take(max_title_chars.saturating_sub(3))
                        .collect::<String>()
                )
            } else {
                raw_title
            };

            let mut top_info = row![
                button(
                    row![
                        container(Space::new(6, 6)).style(theme::live_led_style(pulse)),
                        text("LIVE")
                            .font(theme::FONT_MONO_BOLD)
                            .size(10)
                            .color(theme::SPECTRAL_RED),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center)
                )
                .padding([3, 8])
                .style(theme::danger_button)
                .on_press(Message::SyncLiveEdge),
                text(active.info.username.to_uppercase())
                    .font(theme::FONT_MONO_BOLD)
                    .size(14)
                    .color(theme::TEXT_PRIMARY),
                text("//")
                    .font(theme::FONT_MONO)
                    .size(13)
                    .color(theme::BORDER_TICK),
                text(title_display)
                    .size(13)
                    .shaping(text::Shaping::Advanced)
                    .wrapping(text::Wrapping::None)
                    .color(theme::TEXT_SECONDARY)
                    .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center);

            if show_category && !category_text.is_empty() {
                let cat_short = if category_text.chars().count() > 22 {
                    format!("{}...", category_text.chars().take(19).collect::<String>())
                } else {
                    category_text
                };
                top_info = top_info.push(
                    text(cat_short)
                        .font(theme::FONT_MONO_BOLD)
                        .size(11)
                        .color(theme::SPECTRAL_GREEN),
                );
            }

            if show_uptime && !uptime_text.is_empty() {
                top_info = top_info.push(
                    container(
                        text(format!("UP {uptime_text}"))
                            .font(theme::FONT_MONO)
                            .size(11)
                            .color(theme::SPECTRAL_CYAN),
                    )
                    .padding([2, 7])
                    .style(theme::telemetry_box_style),
                );
            }

            if show_viewers && !viewers_text.is_empty() {
                top_info = top_info.push(
                    container(
                        text(viewers_text)
                            .font(theme::FONT_MONO)
                            .size(11)
                            .color(theme::TEXT_SECONDARY),
                    )
                    .padding([2, 7])
                    .style(theme::telemetry_box_style),
                );
            }

            let compact_controls = m.left_stage_w < 780.0;
            let slider_w = if compact_controls {
                82.0
            } else if m.left_stage_w < 920.0 {
                104.0
            } else {
                128.0
            };

            let quality_widget: Element<'_, Message> = if compact_controls {
                if let Some(q) = active.qualities.get(active.selected_quality_idx) {
                    let next_idx = (active.selected_quality_idx + 1) % active.qualities.len().max(1);
                    button(
                        text(q.label.to_uppercase())
                            .font(theme::FONT_MONO_BOLD)
                            .size(11),
                    )
                    .padding([5, 8])
                    .style(theme::active_hud_button)
                    .on_press(Message::SwitchQuality(next_idx))
                    .into()
                } else {
                    Space::with_width(0).into()
                }
            } else {
                let mut quality_pills = Row::new().spacing(4);
                for (idx, q) in active.qualities.iter().enumerate() {
                    let is_selected = idx == active.selected_quality_idx;
                    quality_pills = quality_pills.push(
                        button(
                            text(q.label.to_uppercase())
                                .font(theme::FONT_MONO_BOLD)
                                .size(11),
                        )
                        .padding([5, 7])
                        .style(if is_selected {
                            theme::active_hud_button
                        } else {
                            theme::hud_button
                        })
                        .on_press(Message::SwitchQuality(idx)),
                    );
                }
                quality_pills.into()
            };

            let controls = row![
                button(
                    text(if self.paused { "PLAY" } else { "PAUSA" })
                        .font(theme::FONT_MONO_BOLD)
                        .size(11)
                )
                .padding([6, 10])
                .style(if self.paused {
                    theme::active_hud_button
                } else {
                    theme::hud_button
                })
                .on_press(Message::TogglePause),
                button(
                    text(if self.muted { "UNMUTE" } else { "MUTE" })
                        .font(theme::FONT_MONO_BOLD)
                        .size(11)
                )
                .padding([6, 10])
                .style(if self.muted {
                    theme::danger_button
                } else {
                    theme::hud_button
                })
                .on_press(Message::ToggleMute),
                text(format!("{:03}%", self.volume.round() as i32))
                    .font(theme::FONT_MONO)
                    .size(11)
                    .color(theme::TEXT_SECONDARY)
                    .width(Length::Fixed(34.0)),
                slider(0.0..=100.0, self.volume, Message::VolumeChanged)
                    .step(2.0)
                    .width(Length::Fixed(slider_w))
                    .style(theme::hud_slider),
                Space::with_width(Length::Fill),
                quality_widget,
                button(text("FULL").font(theme::FONT_MONO_BOLD).size(11))
                    .padding([6, 9])
                    .style(theme::hud_button)
                    .on_press(Message::ToggleFullscreen),
                button(text("STOP").font(theme::FONT_MONO_BOLD).size(11))
                    .padding([6, 10])
                    .style(theme::danger_button)
                    .on_press(Message::StopPlayback),
            ]
            .spacing(if compact_controls { 6 } else { 8 })
            .align_y(Alignment::Center);

            column![top_info, controls].spacing(10).into()
        } else {
            row![
                container(Space::new(6, 6))
                    .style(theme::signal_led_style(theme::SPECTRAL_CYAN, pulse)),
                text("STANDBY // INGRESÁ UN CANAL ARRIBA O ELEGÍ UN FAVORITO")
                    .font(theme::FONT_MONO)
                    .size(12)
                    .color(theme::TEXT_MUTED),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
        };

        container(content)
            .padding([10, 14])
            .height(Length::Fixed(m.bottom_bar_h))
            .width(Length::Fill)
            .align_y(Alignment::Center)
            .style(theme::bar_style)
            .into()
    }

    fn view_sidebar(&self, width: f32) -> Element<'_, Message> {
        let tab_btn = |label: String, tab: SidebarTab| {
            let active = self.sidebar_tab == tab;
            button(text(label).font(theme::FONT_MONO_BOLD).size(11))
                .padding([7, 10])
                .style(if active {
                    theme::active_hud_button
                } else {
                    theme::hud_button
                })
                .on_press(Message::SelectSidebarTab(tab))
        };

        let tabs = row![
            tab_btn("CHAT".into(), SidebarTab::Chat),
            tab_btn(
                format!("FAVS ({})", self.config.favorites.len()),
                SidebarTab::Favorites
            ),
            tab_btn("SYS".into(), SidebarTab::Settings),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let body: Element<'_, Message> = match self.sidebar_tab {
            SidebarTab::Chat => self.view_chat_tab(),
            SidebarTab::Favorites => self.view_favorites_tab(),
            SidebarTab::Settings => self.view_settings_tab(),
        };

        mouse_area(
            container(column![tabs, horizontal_rule(1), body].spacing(10))
                .padding(12)
                .width(Length::Fixed(width))
                .height(Length::Fill)
                .style(theme::sidebar_style),
        )
        .on_enter(Message::SidebarHovered(true))
        .on_exit(Message::SidebarHovered(false))
        .into()
    }

    fn view_chat_tab(&self) -> Element<'_, Message> {
        let t = self.anim_elapsed_ms as f32 / 1000.0;
        let pulse = 0.5 + 0.5 * (t * 3.5).sin().abs();

        let status_color = if self.chat_connected {
            theme::SPECTRAL_GREEN
        } else {
            theme::TEXT_MUTED
        };

        let chat_meta = row![
            container(
                text(format!("7TV // {:04}", self.emote_set.len()))
                    .font(theme::FONT_MONO_BOLD)
                    .size(10)
            )
            .padding([3, 7])
            .style(theme::signal_badge_style(theme::SPECTRAL_CYAN)),
            Space::with_width(Length::Fill),
            button(
                row![
                    container(Space::new(6, 6)).style(theme::signal_led_style(status_color, pulse)),
                    text(self.chat_status.to_uppercase())
                        .font(theme::FONT_MONO_BOLD)
                        .size(10)
                        .color(status_color),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
            )
            .padding([3, 7])
            .style(theme::hud_button)
            .on_press(Message::ReconnectChat),
        ]
        .align_y(Alignment::Center);

        let messages_view: Element<'_, Message> = if self.chat_messages.is_empty() {
            container(
                column![
                    text("NO SIGNAL // CHAT")
                        .font(theme::FONT_MONO_BOLD)
                        .size(12)
                        .color(theme::TEXT_SECONDARY),
                    text("Abrí un canal en vivo para recibir mensajes y emotes animados de 7TV.")
                        .size(12)
                        .color(theme::TEXT_MUTED),
                ]
                .spacing(6)
                .align_x(Alignment::Center),
            )
            .padding(16)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .into()
        } else {
            let mut feed = Column::new().spacing(2);
            for (idx, msg) in self.chat_messages.iter().enumerate() {
                let mut line = Row::new()
                    .spacing(4)
                    .align_y(Alignment::Center)
                    .push(
                        text(format!("{}:", msg.sender))
                            .font(theme::FONT_UI_SEMIBOLD)
                            .size(13)
                            .color(msg.color),
                    );

                for seg in &msg.segments {
                    match seg {
                        ChatSegment::Text(t) => {
                            line = line.push(
                                text(t)
                                    .size(13)
                                    .shaping(text::Shaping::Advanced)
                                    .color(theme::TEXT_PRIMARY),
                            );
                        }
                        ChatSegment::Emote { key, name, .. } => {
                            if let Some(cached) = self.emote_cache.get(key) {
                                let handle = cached.handle_at(self.anim_elapsed_ms);
                                line = line.push(
                                    image(handle)
                                        .height(Length::Fixed(24.0))
                                        .content_fit(iced::ContentFit::Contain),
                                );
                            } else {
                                line = line.push(
                                    text(name)
                                        .font(theme::FONT_MONO_BOLD)
                                        .size(11)
                                        .color(theme::SPECTRAL_CYAN),
                                );
                            }
                        }
                    }
                }

                let row_box = container(line.wrap()).padding([4, 7]).width(Length::Fill);
                let styled = if idx % 2 == 1 {
                    row_box.style(theme::chat_row_alt_style)
                } else {
                    row_box
                };
                feed = feed.push(styled);
            }

            scrollable(feed.padding(iced::Padding::new(2.0).right(8.0)))
                .id(self.chat_scroll_id.clone())
                .height(Length::Fill)
                .width(Length::Fill)
                .into()
        };

        let footer = row![
            checkbox("AUTO-SCROLL", self.chat_autoscroll)
                .on_toggle(Message::ToggleChatAutoscroll)
                .size(14)
                .text_size(11)
                .font(theme::FONT_MONO)
                .style(theme::hud_checkbox),
            Space::with_width(Length::Fill),
            text(format!(
                "{:03}/{:03}",
                self.chat_messages.len(),
                MAX_CHAT_MESSAGES
            ))
            .font(theme::FONT_MONO)
            .size(11)
            .color(theme::TEXT_MUTED),
            button(text("CLR").font(theme::FONT_MONO_BOLD).size(11))
                .padding([4, 8])
                .style(theme::hud_button)
                .on_press(Message::ClearChat),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let emote_picker_drawer: Element<'_, Message> = if self.emote_picker_open {
            let (items, _total, total_pages) = self.picker_page_items();
            let current_page = self.emote_picker_page.min(total_pages.saturating_sub(1));

            let picker_tabs = row![
                button(
                    text(format!("7TV ({})", self.emote_set.len()))
                        .font(theme::FONT_MONO_BOLD)
                        .size(10)
                )
                .padding([4, 7])
                .style(if self.emote_picker_tab == EmotePickerTab::SevenTv {
                    theme::active_hud_button
                } else {
                    theme::hud_button
                })
                .on_press(Message::SelectEmotePickerTab(EmotePickerTab::SevenTv)),
                button(
                    text(format!("KICK ({})", self.emote_set.kick_len()))
                        .font(theme::FONT_MONO_BOLD)
                        .size(10)
                )
                .padding([4, 7])
                .style(if self.emote_picker_tab == EmotePickerTab::Kick {
                    theme::active_hud_button
                } else {
                    theme::hud_button
                })
                .on_press(Message::SelectEmotePickerTab(EmotePickerTab::Kick)),
                text_input("FILTRAR...", &self.emote_picker_query)
                    .font(theme::FONT_MONO)
                    .on_input(Message::EmotePickerQueryChanged)
                    .padding([4, 7])
                    .size(11)
                    .style(theme::hud_input),
            ]
            .spacing(5)
            .align_y(Alignment::Center);

            let grid: Element<'_, Message> = if items.is_empty() {
                container(
                    text("SIN EMOTES PARA MOSTRAR")
                        .font(theme::FONT_MONO)
                        .size(11)
                        .color(theme::TEXT_MUTED),
                )
                .padding(12)
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .into()
            } else {
                let mut rows_col = Column::new().spacing(4);
                for chunk in items.chunks(7) {
                    let mut tile_row = Row::new().spacing(4).align_y(Alignment::Center);
                    for item in chunk {
                        let tile_content: Element<'_, Message> =
                            if let Some(cached) = self.emote_cache.get(&item.key) {
                                let handle = cached.handle_at(self.anim_elapsed_ms);
                                image(handle)
                                    .width(Length::Fixed(28.0))
                                    .height(Length::Fixed(28.0))
                                    .content_fit(iced::ContentFit::Contain)
                                    .into()
                            } else {
                                text(item.name.chars().take(5).collect::<String>())
                                    .font(theme::FONT_MONO)
                                    .size(9)
                                    .color(theme::SPECTRAL_CYAN)
                                    .into()
                            };

                        tile_row = tile_row.push(
                            button(
                                container(tile_content)
                                    .width(Length::Fixed(34.0))
                                    .height(Length::Fixed(34.0))
                                    .align_x(Alignment::Center)
                                    .align_y(Alignment::Center),
                            )
                            .padding(2)
                            .style(theme::hud_button)
                            .on_press(Message::InsertEmote(item.insert_text.clone())),
                        );
                    }
                    rows_col = rows_col.push(tile_row);
                }

                scrollable(rows_col.padding(iced::Padding::new(0.0).right(6.0)))
                    .height(Length::Fixed(146.0))
                    .width(Length::Fill)
                    .into()
            };

            let pager = row![
                button(text("<").font(theme::FONT_MONO_BOLD).size(10))
                    .padding([3, 9])
                    .style(theme::hud_button)
                    .on_press_maybe((current_page > 0).then_some(Message::EmotePickerPrevPage)),
                Space::with_width(Length::Fill),
                text(format!("PÁG {:02}/{:02}", current_page + 1, total_pages))
                    .font(theme::FONT_MONO)
                    .size(10)
                    .color(theme::TEXT_SECONDARY),
                Space::with_width(Length::Fill),
                button(text(">").font(theme::FONT_MONO_BOLD).size(10))
                    .padding([3, 9])
                    .style(theme::hud_button)
                    .on_press_maybe(
                        (current_page + 1 < total_pages).then_some(Message::EmotePickerNextPage)
                    ),
            ]
            .align_y(Alignment::Center);

            container(column![picker_tabs, grid, pager].spacing(6))
                .padding(8)
                .width(Length::Fill)
                .style(theme::module_card_style)
                .into()
        } else {
            Space::with_height(0).into()
        };

        // Live visual preview of the chat input whenever it contains any 7TV or Kick emote
        let input_preview: Element<'_, Message> = if !self.chat_input.trim().is_empty() {
            let preview_segs = parse_message_segments(&self.chat_input, &self.emote_set);
            let has_emote = preview_segs
                .iter()
                .any(|s| matches!(s, ChatSegment::Emote { .. }));
            if has_emote {
                let mut prev_row = Row::new().spacing(4).align_y(Alignment::Center).push(
                    text("PREVIEW:")
                        .font(theme::FONT_MONO_BOLD)
                        .size(10)
                        .color(theme::SPECTRAL_CYAN),
                );
                for seg in preview_segs {
                    match seg {
                        ChatSegment::Text(t) => {
                            prev_row = prev_row.push(
                                text(t)
                                    .size(12)
                                    .shaping(text::Shaping::Advanced)
                                    .color(theme::TEXT_PRIMARY),
                            );
                        }
                        ChatSegment::Emote { key, name, .. } => {
                            if let Some(cached) = self.emote_cache.get(&key) {
                                let handle = cached.handle_at(self.anim_elapsed_ms);
                                prev_row = prev_row.push(
                                    image(handle)
                                        .height(Length::Fixed(22.0))
                                        .content_fit(iced::ContentFit::Contain),
                                );
                            } else {
                                prev_row = prev_row.push(
                                    text(name)
                                        .font(theme::FONT_MONO)
                                        .size(10)
                                        .color(theme::SPECTRAL_CYAN),
                                );
                            }
                        }
                    }
                }
                container(prev_row.wrap())
                    .padding([5, 8])
                    .width(Length::Fill)
                    .style(theme::telemetry_box_style)
                    .into()
            } else {
                Space::with_height(0).into()
            }
        } else {
            Space::with_height(0).into()
        };

        let composer: Element<'_, Message> = if self.config.oauth_tokens.is_some() {
            let can_send = !self.chat_sending
                && !self.chat_input.trim().is_empty()
                && self.active.as_ref().and_then(|a| a.info.user_id).is_some();

            let mut box_col = Column::new().spacing(6);
            if let Some(err) = &self.chat_send_error {
                box_col = box_col.push(
                    text(err)
                        .font(theme::FONT_MONO)
                        .size(11)
                        .color(theme::SPECTRAL_RED),
                );
            }
            box_col
                .push(
                    row![
                        button(text("EMOTES").font(theme::FONT_MONO_BOLD).size(10))
                            .padding([8, 8])
                            .style(if self.emote_picker_open {
                                theme::active_hud_button
                            } else {
                                theme::hud_button
                            })
                            .on_press(Message::ToggleEmotePicker),
                        text_input("TX // MENSAJE AL CHAT...", &self.chat_input)
                            .on_input(Message::ChatInputChanged)
                            .on_submit(Message::SendChatMessage)
                            .padding([8, 10])
                            .size(13)
                            .style(theme::hud_input),
                        button(
                            text(if self.chat_sending { "..." } else { "TX" })
                                .font(theme::FONT_MONO_BOLD)
                                .size(12)
                        )
                        .padding([8, 12])
                        .style(theme::primary_button)
                        .on_press_maybe(can_send.then_some(Message::SendChatMessage)),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .into()
        } else {
            row![
                button(text("EMOTES").font(theme::FONT_MONO_BOLD).size(10))
                    .padding([8, 8])
                    .style(if self.emote_picker_open {
                        theme::active_hud_button
                    } else {
                        theme::hud_button
                    })
                    .on_press(Message::ToggleEmotePicker),
                button(
                    text("LOGIN OAUTH EN [SYS] PARA CHATEAR")
                        .font(theme::FONT_MONO_BOLD)
                        .size(10)
                        .align_x(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([8, 8])
                .style(theme::hud_button)
                .on_press(Message::SelectSidebarTab(SidebarTab::Settings)),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into()
        };

        column![
            chat_meta,
            messages_view,
            horizontal_rule(1),
            footer,
            emote_picker_drawer,
            input_preview,
            composer
        ]
        .spacing(8)
        .height(Length::Fill)
        .into()
    }

    fn view_favorites_tab(&self) -> Element<'_, Message> {
        let mut col = Column::new().spacing(8);

        // Header + manual refresh button
        col = col.push(
            row![
                text("FAVORITOS")
                    .font(theme::FONT_MONO_BOLD)
                    .size(11)
                    .color(theme::SPECTRAL_CYAN),
                Space::with_width(Length::Fill),
                button(
                    text(if self.previews_loading {
                        "SYNC..."
                    } else {
                        "REFRESH"
                    })
                    .font(theme::FONT_MONO_BOLD)
                    .size(10)
                )
                .padding([4, 8])
                .style(theme::hud_button)
                .on_press(Message::RefreshPreviewsTick),
            ]
            .align_y(Alignment::Center),
        );

        if self.config.favorites.is_empty() {
            col = col.push(
                text("SIN FAVORITOS. INGRESÁ UN CANAL ARRIBA Y TOCÁ '+ FAV'.")
                    .font(theme::FONT_MONO)
                    .size(11)
                    .color(theme::TEXT_MUTED),
            );
        } else {
            // Sort live favorites first
            let mut favs: Vec<&String> = self.config.favorites.iter().collect();
            favs.sort_by_key(|slug| {
                let live = self
                    .channel_previews
                    .get(*slug)
                    .is_some_and(|p| p.info.is_live);
                !live
            });

            for fav in favs {
                let preview = self.channel_previews.get(fav);
                let is_live = preview.is_some_and(|p| p.info.is_live);
                let viewers_txt = preview
                    .and_then(|p| p.info.viewers)
                    .filter(|_| is_live)
                    .map(|v| format!("{v}"))
                    .unwrap_or_else(|| "OFF".into());
                let cat_txt = preview
                    .and_then(|p| p.info.category.as_deref())
                    .filter(|_| is_live)
                    .unwrap_or("");

                let mut name_col = Column::new().spacing(2).push(
                    text(fav.to_uppercase())
                        .font(theme::FONT_MONO_BOLD)
                        .size(12)
                        .color(if is_live {
                            theme::TEXT_PRIMARY
                        } else {
                            theme::TEXT_SECONDARY
                        }),
                );
                if !cat_txt.is_empty() {
                    name_col = name_col.push(
                        text(cat_txt.to_uppercase())
                            .font(theme::FONT_MONO)
                            .size(9)
                            .color(theme::SPECTRAL_GREEN),
                    );
                }

                let item_row = row![
                    container(Space::new(6, 6)).style(theme::signal_led_style(
                        if is_live {
                            theme::SPECTRAL_GREEN
                        } else {
                            theme::TEXT_DISABLED
                        },
                        1.0
                    )),
                    name_col.width(Length::Fill),
                    text(viewers_txt)
                        .font(theme::FONT_MONO)
                        .size(11)
                        .color(if is_live {
                            theme::SPECTRAL_CYAN
                        } else {
                            theme::TEXT_MUTED
                        }),
                ]
                .spacing(8)
                .align_y(Alignment::Center);

                col = col.push(
                    row![
                        button(item_row)
                            .width(Length::Fill)
                            .padding([7, 10])
                            .style(theme::hud_button)
                            .on_press(Message::LaunchChannel(fav.clone())),
                        button(text("x").font(theme::FONT_MONO).size(11))
                            .padding([7, 9])
                            .style(theme::ghost_danger_button)
                            .on_press(Message::RemoveFavorite(fav.clone())),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );
            }
        }

        // Watched history section
        col = col
            .push(Space::with_height(4))
            .push(horizontal_rule(1))
            .push(
                row![
                    text(format!("HISTORIAL ({})", self.config.recent_channels.len()))
                        .font(theme::FONT_MONO_BOLD)
                        .size(11)
                        .color(theme::SPECTRAL_YELLOW),
                    Space::with_width(Length::Fill),
                    button(text("CLR").font(theme::FONT_MONO_BOLD).size(10))
                        .padding([4, 8])
                        .style(theme::hud_button)
                        .on_press(Message::ClearHistory),
                ]
                .align_y(Alignment::Center),
            );

        if self.config.recent_channels.is_empty() {
            col = col.push(
                text("LOS CANALES QUE MIRES APARECERÁN AQUÍ.")
                    .font(theme::FONT_MONO)
                    .size(11)
                    .color(theme::TEXT_MUTED),
            );
        } else {
            for recent in &self.config.recent_channels {
                let is_fav = self.config.favorites.iter().any(|f| f == recent);
                let is_live = self
                    .channel_previews
                    .get(recent)
                    .is_some_and(|p| p.info.is_live);

                let mut r = row![
                    button(
                        row![
                            container(Space::new(5, 5)).style(theme::signal_led_style(
                                if is_live {
                                    theme::SPECTRAL_GREEN
                                } else {
                                    theme::TEXT_DISABLED
                                },
                                1.0
                            )),
                            text(recent.to_uppercase())
                                .font(theme::FONT_MONO)
                                .size(11)
                                .color(theme::TEXT_SECONDARY),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center)
                    )
                    .width(Length::Fill)
                    .padding([6, 10])
                    .style(theme::hud_button)
                    .on_press(Message::LaunchChannel(recent.clone())),
                ]
                .spacing(5);

                if !is_fav {
                    r = r.push(
                        button(text("+").font(theme::FONT_MONO_BOLD).size(11))
                            .padding([6, 9])
                            .style(theme::hud_button)
                            .on_press(Message::AddFavoriteSlug(recent.clone())),
                    );
                }
                col = col.push(r);
            }
        }

        scrollable(col.padding(iced::Padding::new(0.0).right(6.0)))
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }

    fn view_settings_tab(&self) -> Element<'_, Message> {
        let quality_options: Vec<String> = QUALITY_PRESETS.iter().map(|s| s.to_string()).collect();
        let cache_options: Vec<u32> = CACHE_PRESETS.to_vec();

        let mut content = column![
            text("SYS // PERFIL LOW-RAM")
                .font(theme::FONT_MONO_BOLD)
                .size(12)
                .color(theme::SPECTRAL_CYAN),
            text("Aplica al abrir el próximo stream.")
                .size(12)
                .color(theme::TEXT_MUTED),
            row![
                text("CALIDAD:")
                    .font(theme::FONT_MONO)
                    .size(11)
                    .color(theme::TEXT_SECONDARY)
                    .width(Length::Fixed(96.0)),
                pick_list(
                    quality_options,
                    Some(self.config.default_quality.clone()),
                    Message::SetDefaultQuality
                )
                .font(theme::FONT_MONO)
                .text_size(12)
                .style(theme::hud_pick_list),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                text("CACHÉ MIB:")
                    .font(theme::FONT_MONO)
                    .size(11)
                    .color(theme::TEXT_SECONDARY)
                    .width(Length::Fixed(96.0)),
                pick_list(
                    cache_options,
                    Some(self.config.max_cache_mb),
                    Message::SetCacheLimit
                )
                .font(theme::FONT_MONO)
                .text_size(12)
                .style(theme::hud_pick_list),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            checkbox("BAJA LATENCIA (LHLS)", self.config.low_latency)
                .on_toggle(Message::ToggleLowLatency)
                .size(15)
                .text_size(11)
                .font(theme::FONT_MONO)
                .style(theme::hud_checkbox),
            checkbox("SIN BARRA LUA DE MPV", self.config.no_osc)
                .on_toggle(Message::ToggleNoOsc)
                .size(15)
                .text_size(11)
                .font(theme::FONT_MONO)
                .style(theme::hud_checkbox),
            checkbox("MODO SOLO AUDIO", self.config.audio_only)
                .on_toggle(Message::ToggleAudioOnly)
                .size(15)
                .text_size(11)
                .font(theme::FONT_MONO)
                .style(theme::hud_checkbox),
            Space::with_height(6),
            horizontal_rule(1),
            Space::with_height(4),
            text("CUENTA // CHAT DE KICK")
                .font(theme::FONT_MONO_BOLD)
                .size(12)
                .color(theme::SPECTRAL_CYAN),
        ]
        .spacing(10)
        .padding(iced::Padding::new(6.0).right(10.0));

        // --- Guided OAuth Section (collapsed cleanly when already connected!) ---
        let is_logged_in = self.config.oauth_tokens.is_some();
        let show_wizard = !is_logged_in || self.oauth_setup_open;

        if let Some(tokens) = &self.config.oauth_tokens {
            let label = tokens
                .username
                .as_deref()
                .map(|u| format!("CONECTADO // @{}", u.to_uppercase()))
                .unwrap_or_else(|| "CONECTADO // SESIÓN ACTIVA".to_string());

            content = content
                .push(
                    row![
                        container(text(label).font(theme::FONT_MONO_BOLD).size(11))
                            .padding([6, 10])
                            .width(Length::Fill)
                            .style(theme::signal_badge_style(theme::SPECTRAL_GREEN)),
                        button(text("SALIR").font(theme::FONT_MONO_BOLD).size(11))
                            .padding([6, 10])
                            .style(theme::danger_button)
                            .on_press(Message::LogoutOAuth),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .push(
                    button(
                        text(if self.oauth_setup_open {
                            "v OCULTAR CONFIGURACIÓN DE APP"
                        } else {
                            "> EDITAR CREDENCIALES DE KICK"
                        })
                        .font(theme::FONT_MONO)
                        .size(10)
                        .color(theme::TEXT_MUTED),
                    )
                    .padding([5, 8])
                    .width(Length::Fill)
                    .style(theme::hud_button)
                    .on_press(Message::ToggleOAuthSetup),
                );
        } else {
            content = content.push(
                text("Vinculá tu cuenta en 3 pasos rápidos para escribir en el chat (100% local, sin servidores externos):")
                    .size(12)
                    .color(theme::TEXT_MUTED),
            );
        }

        if show_wizard {
            let step_1 = container(
                column![
                    row![
                        container(text("PASO 1").font(theme::FONT_MONO_BOLD).size(9))
                            .padding([2, 6])
                            .style(theme::signal_badge_style(theme::SPECTRAL_CYAN)),
                        text("Creá tu app en Kick")
                            .font(theme::FONT_UI_SEMIBOLD)
                            .size(12)
                            .color(theme::TEXT_PRIMARY),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    text("Tocá 'Create New', poné cualquier nombre (ej. KickLite) y marcá: Read user information + Write to chat feed.")
                        .size(11)
                        .color(theme::TEXT_SECONDARY),
                    button(
                        text("ABRIR KICK DEVELOPER ->")
                            .font(theme::FONT_MONO_BOLD)
                            .size(11)
                            .width(Length::Fill)
                            .align_x(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .padding([7, 10])
                    .style(theme::hud_button)
                    .on_press(Message::OpenExternalUrl(
                        "https://kick.com/settings/developer".into(),
                    )),
                ]
                .spacing(7),
            )
            .padding(10)
            .width(Length::Fill)
            .style(theme::module_card_style);

            let step_2 = container(
                column![
                    row![
                        container(text("PASO 2").font(theme::FONT_MONO_BOLD).size(9))
                            .padding([2, 6])
                            .style(theme::signal_badge_style(theme::SPECTRAL_CYAN)),
                        text("Pegá esto en Redirect URL")
                            .font(theme::FONT_UI_SEMIBOLD)
                            .size(12)
                            .color(theme::TEXT_PRIMARY),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    row![
                        container(
                            text(OAUTH_REDIRECT_URI)
                                .font(theme::FONT_MONO)
                                .size(10)
                                .color(theme::SPECTRAL_YELLOW)
                        )
                        .padding([6, 8])
                        .width(Length::Fill)
                        .style(theme::telemetry_box_style),
                        button(
                            text(if self.redirect_copied {
                                "COPIADO"
                            } else {
                                "COPIAR"
                            })
                            .font(theme::FONT_MONO_BOLD)
                            .size(10),
                        )
                        .padding([6, 9])
                        .style(if self.redirect_copied {
                            theme::active_hud_button
                        } else {
                            theme::hud_button
                        })
                        .on_press(Message::CopyRedirectUri),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                ]
                .spacing(7),
            )
            .padding(10)
            .width(Length::Fill)
            .style(theme::module_card_style);

            let can_login = !self.auth_in_progress
                && !self.config.kick_client_id.trim().is_empty()
                && !self.config.kick_client_secret.trim().is_empty();

            let mut step_3_col = column![
                row![
                    container(text("PASO 3").font(theme::FONT_MONO_BOLD).size(9))
                        .padding([2, 6])
                        .style(theme::signal_badge_style(theme::SPECTRAL_CYAN)),
                    text("Pegá tus claves y conectá")
                        .font(theme::FONT_UI_SEMIBOLD)
                        .size(12)
                        .color(theme::TEXT_PRIMARY),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                text("CLIENT ID")
                    .font(theme::FONT_MONO)
                    .size(10)
                    .color(theme::TEXT_SECONDARY),
                text_input("Pegá el Client ID de Kick...", &self.config.kick_client_id)
                    .font(theme::FONT_MONO)
                    .on_input(Message::ClientIdChanged)
                    .padding([7, 10])
                    .size(12)
                    .style(theme::hud_input),
                text("CLIENT SECRET")
                    .font(theme::FONT_MONO)
                    .size(10)
                    .color(theme::TEXT_SECONDARY),
                text_input(
                    "Pegá el Client Secret de Kick...",
                    &self.config.kick_client_secret
                )
                .font(theme::FONT_MONO)
                .on_input(Message::ClientSecretChanged)
                .secure(true)
                .padding([7, 10])
                .size(12)
                .style(theme::hud_input),
            ]
            .spacing(7);

            if !is_logged_in {
                step_3_col = step_3_col.push(
                    button(
                        text(if self.auth_in_progress {
                            "ESPERANDO NAVEGADOR..."
                        } else {
                            "INICIAR SESIÓN CON KICK"
                        })
                        .font(theme::FONT_MONO_BOLD)
                        .size(12)
                        .align_x(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .padding([9, 14])
                    .style(theme::primary_button)
                    .on_press_maybe(can_login.then_some(Message::StartOAuthLogin)),
                );
                if !can_login && !self.auth_in_progress {
                    step_3_col = step_3_col.push(
                        text("Completá Client ID y Secret arriba para activar el botón.")
                            .size(11)
                            .color(theme::TEXT_MUTED),
                    );
                }
            }

            let step_3 = container(step_3_col)
                .padding(10)
                .width(Length::Fill)
                .style(theme::module_card_style);

            content = content.push(step_1).push(step_2).push(step_3);
        }

        if let Some(status) = &self.auth_status {
            content = content.push(
                text(status)
                    .font(theme::FONT_MONO)
                    .size(11)
                    .color(if status.starts_with("Error:") {
                        theme::SPECTRAL_RED
                    } else {
                        theme::SPECTRAL_GREEN
                    }),
            );
        }

        // --- Friendly Favorites / Followed Channels Import ---
        let can_import_token =
            !self.import_in_progress && !self.import_token_input.trim().is_empty();
        let can_import_bulk = !self.import_bulk_input.trim().is_empty();

        content = content
            .push(Space::with_height(6))
            .push(horizontal_rule(1))
            .push(Space::with_height(4))
            .push(
                text("FAVS // AGREGAR CANALES")
                    .font(theme::FONT_MONO_BOLD)
                    .size(12)
                    .color(theme::SPECTRAL_CYAN),
            )
            .push(
                text("Pegá nombres o links (ej. kick.com/elmiillor), separados por coma, espacio o línea:")
                    .size(12)
                    .color(theme::TEXT_MUTED),
            )
            .push(
                row![
                    text_input("elmiillor, kick.com/grafo...", &self.import_bulk_input)
                        .font(theme::FONT_MONO)
                        .on_input(Message::ImportBulkChanged)
                        .on_submit(Message::RunImportBulk)
                        .padding([7, 10])
                        .size(12)
                        .style(theme::hud_input),
                    button(text("SUMAR").font(theme::FONT_MONO_BOLD).size(11))
                        .padding([7, 10])
                        .style(theme::primary_button)
                        .on_press_maybe(can_import_bulk.then_some(Message::RunImportBulk)),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .push(
                button(
                    text("ABRIR MIS SEGUIDOS EN KICK ->")
                        .font(theme::FONT_MONO_BOLD)
                        .size(11)
                        .width(Length::Fill)
                        .align_x(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([7, 10])
                .style(theme::hud_button)
                .on_press(Message::OpenExternalUrl(
                    "https://kick.com/following".into(),
                )),
            )
            .push(
                button(
                    text(if self.advanced_import_open {
                        "v OCULTAR IMPORTACIÓN AVANZADA (F12)"
                    } else {
                        "> IMPORTACIÓN AVANZADA (COOKIE F12)"
                    })
                    .font(theme::FONT_MONO)
                    .size(10)
                    .color(theme::TEXT_MUTED),
                )
                .padding([5, 8])
                .width(Length::Fill)
                .style(theme::hud_button)
                .on_press(Message::ToggleAdvancedImport),
            );

        if self.advanced_import_open {
            let adv_card = container(
                column![
                    text("Importación automática única (el token NO se guarda en disco):")
                        .size(11)
                        .color(theme::TEXT_SECONDARY),
                    text("1. En kick.com logueado, apretá F12 -> Application -> Cookies -> kick.com.")
                        .size(11)
                        .color(theme::TEXT_MUTED),
                    text("2. Copiá el valor de 'session_token' y pegalo acá:")
                        .size(11)
                        .color(theme::TEXT_MUTED),
                    row![
                        text_input("session_token...", &self.import_token_input)
                            .font(theme::FONT_MONO)
                            .on_input(Message::ImportTokenChanged)
                            .secure(true)
                            .padding([7, 10])
                            .size(12)
                            .style(theme::hud_input),
                        button(
                            text(if self.import_in_progress {
                                "..."
                            } else {
                                "IMPORTAR"
                            })
                            .font(theme::FONT_MONO_BOLD)
                            .size(11)
                        )
                        .padding([7, 10])
                        .style(theme::primary_button)
                        .on_press_maybe(can_import_token.then_some(Message::RunImportFollowed)),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                ]
                .spacing(7),
            )
            .padding(10)
            .width(Length::Fill)
            .style(theme::module_card_style);

            content = content.push(adv_card);
        }

        if let Some(status) = &self.import_status {
            content = content.push(
                text(status)
                    .font(theme::FONT_MONO)
                    .size(11)
                    .color(if status.starts_with("Error:") {
                        theme::SPECTRAL_RED
                    } else {
                        theme::SPECTRAL_GREEN
                    }),
            );
        }

        scrollable(content)
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }
}

fn decode_preview_thumbnail(raw: &[u8], target_w: u32, target_h: u32) -> Option<(u32, u32, Vec<u8>)> {
    let img = ::image::load_from_memory(raw).ok()?;
    let resized = img
        .resize_to_fill(
            target_w,
            target_h,
            ::image::imageops::FilterType::Triangle,
        )
        .into_rgba8();
    let (w, h) = resized.dimensions();
    Some((w, h, resized.into_raw()))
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
