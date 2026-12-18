use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use kick_api::{KickClient, select_quality};
use player::{LowRamProfile, MpvPlayer, RamMonitor};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Parser)]
#[command(
    name = "kick-lite",
    version,
    about = "Ultra-lightweight Kick.com stream player in Rust"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect channel status, metadata, and available HLS qualities
    Info {
        /// Kick channel slug, URL (https://kick.com/...), or direct .m3u8 URL
        channel: String,
    },
    /// Play a Kick stream with low-RAM mpv profile and live RAM monitor
    Play {
        /// Kick channel slug, URL (https://kick.com/...), or direct .m3u8 URL
        channel: String,
        /// Target quality: best, worst, 1080p, 720p, 480p, 360p, 160p
        #[arg(short, long, default_value = "best")]
        quality: String,
        /// Audio-only mode (lowest possible RAM/CPU)
        #[arg(long)]
        audio_only: bool,
        /// Hard cap for mpv demuxer forward cache in MiB
        #[arg(long, default_value_t = 8)]
        max_cache_mb: u32,
        /// Disable mpv's built-in Lua OSC bar (saves extra RAM; ideal with external GUI)
        #[arg(long)]
        no_osc: bool,
        /// Custom path to mpv executable (auto-detected if omitted)
        #[arg(long)]
        mpv_path: Option<PathBuf>,
        /// Disable low-latency profile (slightly smoother on unstable connections)
        #[arg(long)]
        no_low_latency: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .without_time()
        .init();

    let cli = Cli::parse();
    let client = KickClient::new()?;

    match cli.command {
        Commands::Info { channel } => cmd_info(&client, &channel).await,
        Commands::Play {
            channel,
            quality,
            audio_only,
            max_cache_mb,
            no_osc,
            mpv_path,
            no_low_latency,
        } => {
            cmd_play(
                &client,
                &channel,
                &quality,
                audio_only,
                max_cache_mb,
                no_osc,
                mpv_path,
                !no_low_latency,
            )
            .await
        }
    }
}

async fn cmd_info(client: &KickClient, channel: &str) -> Result<()> {
    let info = client.resolve_channel(channel).await?;
    println!("Channel:     {} ({})", info.username, info.slug);
    println!("Live:        {}", if info.is_live { "YES" } else { "NO" });
    if let Some(title) = &info.title {
        println!("Title:       {title}");
    }
    if let Some(cat) = &info.category {
        println!("Category:    {cat}");
    }
    if let Some(viewers) = info.viewers {
        println!("Viewers:     {viewers}");
    }
    if let Some(chat_id) = info.chatroom_id {
        println!("Chatroom ID: {chat_id}");
    }

    if info.is_live
        && let Some(playback_url) = &info.playback_url
    {
        let qualities = client.fetch_qualities(playback_url).await?;
        println!("\nAvailable qualities:");
        for (idx, q) in qualities.iter().enumerate() {
            let kbps = q.bandwidth / 1000;
            println!("  [{}] {:<8} ({} kbps)", idx + 1, q.label, kbps);
        }
    } else {
        println!("\nChannel is currently offline.");
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_play(
    client: &KickClient,
    channel: &str,
    quality_selector: &str,
    audio_only: bool,
    max_cache_mb: u32,
    no_osc: bool,
    mpv_path: Option<PathBuf>,
    low_latency: bool,
) -> Result<()> {
    println!("Resolving '{channel}'...");
    let info = client.resolve_channel(channel).await?;
    if !info.is_live {
        anyhow::bail!("channel '{}' is currently offline", info.slug);
    }
    let playback_url = info
        .playback_url
        .as_deref()
        .with_context(|| format!("channel '{}' is offline (no playback URL)", info.slug))?;

    let qualities = client.fetch_qualities(playback_url).await?;
    let selected = select_quality(&qualities, quality_selector)
        .ok_or_else(|| anyhow::anyhow!("no playable HLS streams found"))?;

    println!(
        "Playing {} — {} [{}]",
        info.username,
        info.title.as_deref().unwrap_or("Live"),
        selected.label
    );
    println!("Qualities:");
    for (idx, q) in qualities.iter().enumerate() {
        let marker = if q.url == selected.url { "*" } else { " " };
        println!(" {marker}[{}] {}", idx + 1, q.label);
    }

    let default_profile = LowRamProfile::default();
    let profile = LowRamProfile {
        mpv_binary: mpv_path.unwrap_or(default_profile.mpv_binary),
        demuxer_max_bytes_mib: max_cache_mb,
        demuxer_max_back_bytes_mib: 1,
        low_latency,
        audio_only,
        disable_osc: no_osc,
        window_title: Some(format!("kick-lite — {} [{}]", info.username, selected.label)),
        ..default_profile
    };

    let mut player = MpvPlayer::spawn(&selected.url, &profile).await?;
    let mut ram = RamMonitor::new(player.pid());

    println!("\nControls (type + Enter): [p] pause | [m] mute | [+/-] vol | [1-9] quality | [q] quit");

    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    let mut ticker = tokio::time::interval(Duration::from_secs(3));

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if !player.is_running() {
                    println!("\nmpv window closed.");
                    break;
                }
                let snap = ram.sample();
                println!(
                    "[RAM] app: {:.1} MiB | mpv: {:.1} MiB | total: {:.1} MiB",
                    snap.app_mb, snap.player_mb, snap.total_mb
                );
            }
            line = stdin_lines.next_line() => {
                let Ok(Some(cmd)) = line else { break };
                let cmd = cmd.trim();
                match cmd {
                    "q" | "quit" | "exit" => {
                        player.stop().await;
                        break;
                    }
                    "p" | "pause" => {
                        let _ = player.ipc().toggle_pause().await;
                    }
                    "m" | "mute" => {
                        let _ = player.ipc().toggle_mute().await;
                    }
                    "+" => {
                        let _ = player.ipc().adjust_volume(10.0).await;
                    }
                    "-" => {
                        let _ = player.ipc().adjust_volume(-10.0).await;
                    }
                    num => {
                        if let Ok(idx) = num.parse::<usize>()
                            && idx >= 1
                            && idx <= qualities.len()
                        {
                            let target = &qualities[idx - 1];
                            println!("Switching quality -> {}...", target.label);
                            if let Err(err) = player.switch_url(&target.url).await {
                                eprintln!("Failed to switch quality: {err}");
                            }
                        } else if !cmd.is_empty() {
                            println!("Unknown command '{cmd}'. Use p, m, +, -, 1..{}, or q.", qualities.len());
                        }
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                println!("\nStopping...");
                player.stop().await;
                break;
            }
        }
    }

    if player.is_running() {
        player.stop().await;
    }
    if qualities.is_empty() {
        bail!("unexpected empty qualities");
    }

    Ok(())
}
