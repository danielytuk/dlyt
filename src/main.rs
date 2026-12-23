#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use dlyt::{
    audio, learning, matching, metadata, model, pipeline, providers, review, tagging, updater,
    youtube,
};
use model::{Id3Version, OutputFormat};
use std::path::PathBuf;
use std::sync::{Arc, atomic::AtomicBool};

#[derive(Parser, Debug)]
#[command(name = "dlyt", version, about = "DLYT — lightweight native-Rust YouTube/music downloader and metadata tagger", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
    /// Print verbose diagnostics.
    #[arg(short, long, global = true)]
    verbose: bool,
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
enum Commands {
    /// Download a publicly accessible YouTube video/short, or a playlist.
    Download {
        url: String,
        #[arg(short, long, value_enum, default_value = "mp3")]
        format: CliFormat,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        playlist: bool,
        #[arg(long)]
        single: bool,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=4))]
        jobs: u8,
        #[arg(long, value_enum, default_value = "id3v23")]
        id3_version: CliId3Version,
        #[arg(long)]
        review: bool,
        #[arg(long)]
        no_metadata: bool,
        #[arg(long)]
        skip_existing: bool,
        #[arg(long)]
        resume: bool,
        #[arg(long)]
        retry_failed: bool,
        #[arg(long)]
        checkpoint: Option<PathBuf>,
        /// Optional cookies.txt file for age-restricted/private videos.
        #[arg(long)]
        cookies: Option<PathBuf>,
        /// Optional HTTP/SOCKS proxy URL (for example http://127.0.0.1:8080).
        #[arg(long)]
        proxy: Option<String>,
        /// Enable the optional external yt-dlp engine as a fallback.
        #[arg(long)]
        ytdlp: bool,
        /// Allow the opt-in music-catalog substitute recording as a last resort.
        #[arg(long)]
        allow_catalog: bool,
        /// Total acquisition budget in seconds.
        #[arg(long, default_value_t = 90)]
        download_budget: u64,
    },
    /// Convert a local audio file to MP3/FLAC, optionally identifying metadata.
    Convert {
        path: PathBuf,
        #[arg(short, long, value_enum, default_value = "mp3")]
        format: CliFormat,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        no_metadata: bool,
        #[arg(long, value_enum, default_value = "id3v23")]
        id3_version: CliId3Version,
    },
    /// Show metadata candidates and scores without rendering.
    Metadata { url: String },
    /// Write/edit tags on an existing MP3 or FLAC file.
    Tag {
        path: PathBuf,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        artist: Option<String>,
        #[arg(long)]
        album: Option<String>,
        #[arg(long)]
        album_artist: Option<String>,
        #[arg(long)]
        release_date: Option<String>,
        #[arg(long)]
        genre: Option<String>,
        #[arg(long)]
        track_number: Option<String>,
        #[arg(long)]
        track_total: Option<String>,
        #[arg(long)]
        disc_number: Option<String>,
        #[arg(long)]
        disc_total: Option<String>,
        #[arg(long)]
        isrc: Option<String>,
        #[arg(long)]
        composer: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        copyright: Option<String>,
        #[arg(long)]
        bpm: Option<String>,
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        remixer: Option<String>,
        #[arg(long)]
        lyrics: Option<String>,
        #[arg(long)]
        artwork: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "id3v23")]
        id3_version: CliId3Version,
    },
    /// Inspect or reset conservative local learning.
    Learning {
        #[command(subcommand)]
        command: LearningCommands,
    },
    /// Check for and install a checksummed GitHub release update.
    Update {
        #[arg(long)]
        check: bool,
        #[arg(long)]
        repo_owner: Option<String>,
        #[arg(long)]
        repo_name: Option<String>,
    },
    /// Launch the Slint GUI.
    Gui,
    /// Check which features are compiled and confirm no external tools are required.
    Doctor,
}

#[derive(Subcommand, Debug)]
enum LearningCommands {
    List,
    Reset,
    Show,
    Export,
}
#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliFormat {
    Mp3,
    Flac,
}
impl From<CliFormat> for OutputFormat {
    fn from(value: CliFormat) -> Self {
        match value {
            CliFormat::Mp3 => Self::Mp3,
            CliFormat::Flac => Self::Flac,
        }
    }
}
#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliId3Version {
    #[value(name = "id3v23")]
    V23,
    #[value(name = "id3v24")]
    V24,
}
impl From<CliId3Version> for Id3Version {
    fn from(value: CliId3Version) -> Self {
        match value {
            CliId3Version::V23 => Self::V23,
            CliId3Version::V24 => Self::V24,
        }
    }
}

#[cfg(windows)]
fn hide_console_window() {
    unsafe {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetConsoleWindow() -> *mut core::ffi::c_void;
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn ShowWindow(hwnd: *mut core::ffi::c_void, n_cmd_show: i32) -> i32;
        }
        let hwnd = GetConsoleWindow();
        if !hwnd.is_null() {
            let _ = ShowWindow(hwnd, 0); // SW_HIDE
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Commands::Gui);
    if matches!(command, Commands::Gui) {
        #[cfg(windows)]
        hide_console_window();
    }
    match command {
        Commands::Download {
            url,
            format,
            output,
            playlist,
            single,
            jobs,
            id3_version,
            review,
            no_metadata,
            skip_existing,
            resume,
            retry_failed,
            checkpoint,
            cookies,
            proxy,
            ytdlp,
            allow_catalog,
            download_budget,
        } => {
            let mut playlist = playlist;
            let mut raw_url = url.clone();
            if youtube::playlist_choice_needed(&raw_url) && !playlist && !single {
                println!("Playlist link detected.");
                println!("[1] Download whole playlist");
                println!("[2] Current track only");
                println!("[3] Cancel");
                match review::read_line("Choice [2]")?
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                {
                    "1" | "p" | "playlist" => playlist = true,
                    "3" | "q" | "cancel" => anyhow::bail!("cancelled"),
                    _ => raw_url = youtube::strip_playlist_from_watch_url(&raw_url),
                }
            }
            let url = normalize_url_for_mode(raw_url, playlist, single);
            if !youtube::valid_youtube_url(&url) {
                anyhow::bail!("invalid YouTube watch/shorts/playlist URL");
            }
            let output_dir = output.unwrap_or_else(pipeline::downloads_dir);
            let progress: pipeline::ProgressFn = Arc::new(|e| {
                println!(
                    "[{:3}%] track {}/{} {}",
                    e.overall_percent, e.track_index, e.track_total, e.message
                );
            });
            let cancellation = Arc::new(AtomicBool::new(false));
            let cancel_signal = cancellation.clone();
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    cancel_signal.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
            let base = pipeline::ProcessOptions {
                output_dir,
                format: format.into(),
                id3_version: id3_version.into(),
                review,
                no_metadata,
                skip_existing,
                progress: Some(progress),
                cancellation: Some(cancellation),
                cookies,
                proxy,
                allow_ytdlp: ytdlp,
                allow_catalog,
                download_budget_secs: download_budget,
                ..Default::default()
            };
            if playlist {
                let report = pipeline::run_playlist(
                    &url,
                    pipeline::PlaylistOptions {
                        base,
                        jobs: jobs as usize,
                        resume,
                        retry_failed,
                        checkpoint_path: checkpoint,
                        selected_playlist: None,
                    },
                )
                .await?;
                println!("\nPlaylist: {}", report.playlist_title);
                println!("Output: {}", report.output_dir.display());
                println!(
                    "completed={} skipped={} failed={} cancelled={}",
                    report.completed, report.skipped, report.failed, report.cancelled
                );
                for p in &report.outputs {
                    println!("{}", p.display());
                }
                for e in &report.errors {
                    eprintln!("ERROR {e}");
                }
                println!("checkpoint={}", report.checkpoint_path.display());
                if report.failed > 0 {
                    anyhow::bail!("{} playlist track(s) failed", report.failed);
                }
            } else {
                let processed = pipeline::process_single_video(&url, base).await?;
                println!("Saved: {}", processed.output_path.display());
                print_meta_summary(&processed.meta);
            }
        }
        Commands::Convert {
            path,
            format,
            output,
            no_metadata,
            id3_version,
        } => {
            let output_dir = output.unwrap_or_else(|| {
                path.parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .to_path_buf()
            });
            let converted = convert_local(
                &path,
                output_dir,
                format.into(),
                id3_version.into(),
                no_metadata,
            )
            .await?;
            println!("Saved: {}", converted.display());
        }
        Commands::Metadata { url } => {
            let work = pipeline::temp_work_dir_public();
            tokio::fs::create_dir_all(&work).await?;
            let downloaded = youtube::download_audio(&url, &work).await?;
            let decode_path = downloaded.path.clone();
            let decoded = tokio::task::spawn_blocking(move || {
                audio::decode_to_44k_stereo_detailed(&decode_path)
            })
            .await
            .map_err(|e| anyhow::anyhow!("audio decode worker: {e}"))??;
            let hints = metadata::hints_from_title(
                &downloaded.title,
                &downloaded.channel,
                &downloaded.source_url,
                &downloaded.source_id,
                downloaded
                    .duration_seconds
                    .or(Some(decoded.duration_seconds())),
                "",
                None,
                None,
            );
            let engine = metadata::MetadataEngine::new(providers::http_client()?);
            let result = engine.identify(hints, &decoded.samples).await;
            println!(
                "stop_reason={} auto_filled={}",
                result.stop_reason, result.auto_filled
            );
            println!("\nDiagnostics:");
            for d in &result.diagnostics {
                println!("- {d}");
            }
            let scored = result.candidates;
            review::print_candidates(
                &scored,
                &metadata::hints_from_title(
                    &downloaded.title,
                    &downloaded.channel,
                    &downloaded.source_url,
                    &downloaded.source_id,
                    downloaded.duration_seconds,
                    "",
                    None,
                    None,
                ),
            );
            if let Some(chosen) = result.chosen {
                println!("\nChosen:");
                print_meta_summary(&chosen);
            }
            let _ = tokio::fs::remove_dir_all(&work).await;
        }
        Commands::Tag {
            path,
            title,
            artist,
            album,
            album_artist,
            release_date,
            genre,
            track_number,
            track_total,
            disc_number,
            disc_total,
            isrc,
            composer,
            label,
            copyright,
            bpm,
            key,
            remixer,
            lyrics,
            artwork,
            id3_version,
        } => {
            let format = if path
                .extension()
                .and_then(|x| x.to_str())
                .unwrap_or("")
                .eq_ignore_ascii_case("flac")
            {
                OutputFormat::Flac
            } else {
                OutputFormat::Mp3
            };
            let read_path = path.clone();
            let mut meta =
                tokio::task::spawn_blocking(move || read_existing_tags(&read_path, format))
                    .await
                    .map_err(|e| anyhow::anyhow!("tag read worker: {e}"))?;
            if let Some(v) = title {
                meta.title = v;
            }
            if let Some(v) = artist {
                meta.artist = v;
            }
            if let Some(v) = album {
                meta.album = v;
            }
            if let Some(v) = album_artist {
                meta.album_artist = v;
            }
            if let Some(v) = release_date {
                meta.release_date = v.clone();
                meta.year = v.chars().take(4).collect();
            }
            if let Some(v) = genre {
                meta.genre = v;
            }
            if let Some(v) = track_number {
                meta.track_number = v;
            }
            if let Some(v) = track_total {
                meta.track_total = v;
            }
            if let Some(v) = disc_number {
                meta.disc_number = v;
            }
            if let Some(v) = disc_total {
                meta.disc_total = v;
            }
            if let Some(v) = isrc {
                meta.isrc = v;
            }
            if let Some(v) = composer {
                meta.composer = v;
            }
            if let Some(v) = label {
                meta.label = v;
            }
            if let Some(v) = copyright {
                meta.copyright = v;
            }
            if let Some(v) = bpm {
                meta.bpm = v;
            }
            if let Some(v) = key {
                meta.key = v;
            }
            if let Some(v) = remixer {
                meta.remixer = v;
            }
            if let Some(v) = lyrics {
                meta.lyrics = v;
            }
            if let Some(art_path) = artwork {
                let data = tokio::fs::read(&art_path).await?;
                let mime = tagging::guess_mime(&data).to_string();
                meta.artwork = Some(model::Artwork {
                    data,
                    mime_type: mime,
                    source_url: art_path.display().to_string(),
                    provider: Some(model::Provider::User),
                });
            }
            if meta.album_artist.trim().is_empty() {
                meta.album_artist = meta.artist.clone();
            }
            let tag_path = path.clone();
            let tag_version = id3_version.into();
            tokio::task::spawn_blocking(move || {
                tagging::write_tags(&tag_path, &meta, format, tag_version)
            })
            .await
            .map_err(|e| anyhow::anyhow!("tag worker: {e}"))??;
            println!("Tagged: {}", path.display());
        }
        Commands::Learning { command } => match command {
            LearningCommands::List | LearningCommands::Show => println!("{}", learning::summary()),
            LearningCommands::Reset => {
                learning::reset()?;
                println!("Learning reset.");
            }
            LearningCommands::Export => {
                println!("{}", serde_json::to_string_pretty(&learning::load())?)
            }
        },
        Commands::Update {
            check,
            repo_owner,
            repo_name,
        } => {
            if check {
                println!("[components]\n{}", youtube::components::status());
            } else {
                println!(
                    "[components]\n{}",
                    youtube::components::force_refresh().await
                );
            }
            let result =
                updater::check_for_update(repo_owner.as_deref(), repo_name.as_deref()).await?;
            if check {
                println!("{result:#?}");
            } else if result.update_available {
                println!("Installing update {}…", result.latest_version);
                updater::install_update(result).await?;
            } else {
                println!("Already up to date (current {}).", result.current_version);
            }
        }
        Commands::Gui => {
            #[cfg(feature = "gui")]
            {
                dlyt::gui::run()?;
            }
            #[cfg(not(feature = "gui"))]
            {
                anyhow::bail!("GUI support not compiled (enable feature `gui`)");
            }
        }
        Commands::Doctor => {
            println!(
                "DLYT native Rust; no FFmpeg/FFprobe/yt-dlp/Deno/Python or external runtime tools required."
            );
            println!(
                "MP3 LAME={} FLAC={} Shazam={} YouTube={} SlintGUI={} Updater={} YouTubeMusic={}",
                cfg!(feature = "mp3"),
                cfg!(feature = "flac"),
                cfg!(feature = "shazam"),
                cfg!(feature = "youtube"),
                cfg!(feature = "gui"),
                cfg!(feature = "updater"),
                cfg!(feature = "youtube-music")
            );
            println!(
                "providers=Shazam,iTunes/Apple,MusicBrainz,Deezer,YouTube Music,JioSaavn; output=MP3,FLAC; id3=ID3v2.3,ID3v2.4"
            );
            println!("data_dir={}", learning::data_dir().display());
            println!("{}", youtube::components::status());
            println!(
                "challenge_solver=embedded-QuickJS/EJS native-resilience=visitor-reroll+solver+safe-gate"
            );
            println!(
                "source_ladder=native(VISIONOS→IOS_PRODUCER) → yt-dlp(optional) → configured-endpoint → yt-dl → tubeoffline/ivigo → invidious → piped → samplecut(optional key) → gendownload → music-catalog(opt-in)"
            );
        }
    }
    Ok(())
}

fn normalize_url_for_mode(url: String, playlist: bool, single: bool) -> String {
    if playlist {
        url
    } else if single {
        youtube::strip_playlist_from_watch_url(&url)
    } else {
        url
    }
}
fn print_meta_summary(m: &model::TrackMeta) {
    println!(
        "title={} artist={} album={} release={} genre={} isrc={} confidence={:.2}",
        m.title,
        m.artist,
        m.album,
        if m.release_date.is_empty() {
            &m.year
        } else {
            &m.release_date
        },
        m.genre,
        m.isrc,
        m.confidence
    );
}

async fn convert_local(
    path: &std::path::Path,
    output_dir: PathBuf,
    format: OutputFormat,
    id3_version: Id3Version,
    no_metadata: bool,
) -> Result<PathBuf> {
    let work = pipeline::temp_work_dir_public();
    tokio::fs::create_dir_all(&work).await?;
    let output_dir_clone = output_dir.clone();
    let extension = format.extension();
    let safe =
        matching::sanitize_filename(path.file_stem().and_then(|x| x.to_str()).unwrap_or("audio"));
    let decode_path = path.to_path_buf();
    let native = tokio::task::spawn_blocking(move || audio::decode_native_audio(&decode_path))
        .await
        .map_err(|e| anyhow::anyhow!("audio decode worker: {e}"))??;
    let mut meta = model::TrackMeta::new(model::Provider::Unknown);
    meta.title = safe.clone();
    meta.source_url = path.display().to_string();
    meta.source = "Local".into();
    if !no_metadata {
        let hints = model::SourceHints {
            raw_title: safe.clone(),
            parsed_title: safe.clone(),
            source_type: "local".into(),
            duration_seconds: Some(native.duration_seconds()),
            source_url: meta.source_url.clone(),
            ..Default::default()
        };
        let engine = metadata::MetadataEngine::new(providers::http_client()?);
        let samples_44k = native.to_44k_stereo_cow()?;
        let result = engine.identify(hints, &samples_44k).await;
        if let Some(m) = result.chosen {
            meta = m;
            meta.source_url = path.display().to_string();
        }
    }
    let reserve_dir = output_dir_clone.clone();
    let reserve_stem = meta.output_stem(None, None);
    let output_path = tokio::task::spawn_blocking(move || {
        matching::unique_path_reserve(&reserve_dir, &reserve_stem, extension, None)
    })
    .await
    .map_err(|e| anyhow::anyhow!("output path worker: {e}"))??;
    let render_tmp = output_dir_clone.join(format!(
        ".dlyt-render-{}.{}",
        uuid::Uuid::new_v4(),
        extension
    ));
    let render_tmp_worker = render_tmp.clone();
    let output_path_worker = output_path.clone();
    let source_for_render = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let result = (|| -> Result<()> {
            audio::encode_audio_from_source(
                &source_for_render,
                &native.samples,
                native.channels,
                native.sample_rate,
                native.bits_per_sample,
                &render_tmp_worker,
                format,
            )?;
            tagging::write_tags(&render_tmp_worker, &meta, format, id3_version)?;
            std::fs::rename(&render_tmp_worker, &output_path_worker)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&render_tmp_worker);
        }
        result
    })
    .await
    .map_err(|e| anyhow::anyhow!("render worker: {e}"))??;
    let _ = tokio::fs::remove_dir_all(&work).await;
    Ok(output_path)
}

fn read_existing_tags(path: &std::path::Path, format: OutputFormat) -> model::TrackMeta {
    let mut m = model::TrackMeta::new(model::Provider::User);
    match format {
        OutputFormat::Flac => {
            if let Ok(tag) = metaflac::Tag::read_from_path(path)
                && let Some(vc) = tag.vorbis_comments()
            {
                let get = |k: &str| {
                    vc.comments
                        .get(k)
                        .and_then(|x| x.first())
                        .cloned()
                        .unwrap_or_default()
                };
                m.title = get("TITLE");
                m.artist = get("ARTIST");
                m.album = get("ALBUM");
                m.album_artist = get("ALBUMARTIST");
                m.release_date = get("DATE");
                m.year = m.release_date.chars().take(4).collect();
                m.genre = get("GENRE");
                m.track_number = get("TRACKNUMBER");
                m.track_total = get("TRACKTOTAL").if_empty(get("TOTALTRACKS"));
                m.disc_number = get("DISCNUMBER");
                m.disc_total = get("DISCTOTAL").if_empty(get("TOTALDISCS"));
                m.isrc = get("ISRC");
                m.composer = get("COMPOSER");
                m.label = get("LABEL");
                m.copyright = get("COPYRIGHT");
                m.bpm = get("BPM");
                m.key = get("KEY");
                m.remixer = get("REMIXER");
                m.lyrics = get("LYRICS");
                m.source_url = get("SOURCEURL");
            }
        }
        OutputFormat::Mp3 => {
            if let Ok(tag) = id3::Tag::read_from_path(path) {
                use id3::TagLike;
                m.title = tag.title().unwrap_or("").into();
                m.artist = tag.artist().unwrap_or("").into();
                m.album = tag.album().unwrap_or("").into();
                m.album_artist = tag.album_artist().unwrap_or("").into();
                m.year = tag.year().map(|x| x.to_string()).unwrap_or_default();
                m.genre = tag.genre().unwrap_or("").into();
                m.track_number = tag.track().map(|x| x.to_string()).unwrap_or_default();
                m.track_total = tag
                    .total_tracks()
                    .map(|x| x.to_string())
                    .unwrap_or_default();
                m.disc_number = tag.disc().map(|x| x.to_string()).unwrap_or_default();
                m.disc_total = tag.total_discs().map(|x| x.to_string()).unwrap_or_default();
            }
        }
    }
    if m.album_artist.is_empty() {
        m.album_artist = m.artist.clone();
    }
    m
}

trait IfEmpty {
    fn if_empty(self, other: String) -> String;
}
impl IfEmpty for String {
    fn if_empty(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}
