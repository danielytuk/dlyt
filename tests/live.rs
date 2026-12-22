//! Live network tests. Run with:
//!   cargo test --test live -- --ignored --nocapture

use dlyt::youtube;

#[tokio::test]
#[ignore = "live network: lists a real YouTube playlist"]
async fn live_playlist_listing() {
    let url = "https://www.youtube.com/watch?v=_oTcq5zJCk0&list=PL7tBPYQzCjeLvXv-s1fCCd5UHOTEITeBX&pp=0gcJCZEGa94AFGB0";
    let playlist = youtube::list_playlist(url)
        .await
        .expect("playlist should list");
    assert!(!playlist.entries.is_empty(), "playlist has no entries");
    assert_eq!(playlist.entries[0].id, "_oTcq5zJCk0");
    assert!(
        playlist.entries.len() > 1,
        "expected multiple playlist entries, got {}",
        playlist.entries.len()
    );
    assert!(!playlist.entries[0].title.is_empty());
}

#[tokio::test]
#[ignore = "live network: downloads the three reference videos with default metadata"]
async fn live_reference_videos_download_with_metadata() {
    let urls = [
        "https://www.youtube.com/watch?v=YcVPnX-nML4",
        "https://www.youtube.com/watch?v=r_0JjYUe5jo",
        "https://www.youtube.com/watch?v=2Ax_EIb1zks",
    ];
    let root = std::env::temp_dir().join(format!("dlyt-live-videos-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    for (i, url) in urls.iter().enumerate() {
        let out = root.join(format!("v{}", i + 1));
        std::fs::create_dir_all(&out).unwrap();
        let options = dlyt::pipeline::ProcessOptions {
            output_dir: out.clone(),
            format: dlyt::model::OutputFormat::Mp3,
            ..Default::default()
        };
        let track = dlyt::pipeline::process_single_video(url, options)
            .await
            .unwrap_or_else(|e| panic!("download failed for {url}: {e:#}"));
        assert!(track.output_path.exists(), "missing output for {url}");
        let size = std::fs::metadata(&track.output_path).unwrap().len();
        assert!(size > 500_000, "output too small for {url}: {size}");
        assert!(
            !track.meta.title.trim().is_empty(),
            "missing title for {url}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
#[ignore = "live network: downloads reference audio through the fallback ladder"]
async fn live_reference_audio_fallback_decodes_at_native_speed() {
    let cases = [
        ("https://www.youtube.com/watch?v=YcVPnX-nML4", 285.0_f32),
        ("https://www.youtube.com/watch?v=r_0JjYUe5jo", 266.0_f32),
        ("https://www.youtube.com/watch?v=2Ax_EIb1zks", 236.0_f32),
    ];
    let root = std::env::temp_dir().join(format!("dlyt-live-fallback-{}", uuid::Uuid::new_v4()));
    for (index, (url, expected)) in cases.iter().enumerate() {
        let work = root.join(format!("v{}", index + 1));
        std::fs::create_dir_all(&work).unwrap();
        let options = youtube::DownloadOptions {
            total_budget: std::time::Duration::from_secs(120),
            ..Default::default()
        };
        let audio = youtube::download_audio_with_options(url, &work, &options)
            .await
            .unwrap_or_else(|e| panic!("download failed for {url}: {e:#}"));
        let size = std::fs::metadata(&audio.path).unwrap().len();
        assert!(size > 500_000, "output too small for {url}: {size}");
        assert!(
            audio.attempts.iter().any(|a| a.ok),
            "no successful attempt recorded for {url}"
        );
        let probed = youtube::download::validate_audio(&audio.path, Some(*expected))
            .await
            .unwrap_or_else(|e| panic!("validation failed for {url}: {e:#}"));
        assert!(
            (probed - expected).abs() <= expected * 0.05,
            "decoded duration {probed:.1}s did not match {expected:.1}s for {url}"
        );
        let converted = dlyt::audio::decode_to_44k_stereo_detailed(&audio.path)
            .unwrap_or_else(|e| panic!("conversion decode failed for {url}: {e:#}"));
        assert!(
            (converted.duration_seconds() - expected).abs() <= expected * 0.05,
            "converted duration {:.1}s did not match {expected:.1}s for {url}",
            converted.duration_seconds()
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
#[ignore = "live network: downloads reference audio directly through the yt-dl fallback"]
async fn live_reference_ytdl_source_decodes_at_native_speed() {
    use dlyt::youtube::fallback::{AudioSource, SourceContext};
    use dlyt::youtube::mirrors::YtDlSource;

    let cases = [
        ("YcVPnX-nML4", 285.0_f32),
        ("r_0JjYUe5jo", 266.0_f32),
        ("2Ax_EIb1zks", 236.0_f32),
    ];
    let root = std::env::temp_dir().join(format!("dlyt-live-ytdl-{}", uuid::Uuid::new_v4()));
    for (index, (id, expected)) in cases.iter().enumerate() {
        let work = root.join(format!("v{}", index + 1));
        std::fs::create_dir_all(&work).unwrap();
        let options = youtube::DownloadOptions {
            total_budget: std::time::Duration::from_secs(90),
            ..Default::default()
        };
        let ctx = SourceContext {
            video_id: (*id).to_string(),
            url: format!("https://www.youtube.com/watch?v={id}"),
            work_dir: work,
            options,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(90),
        };
        let audio = YtDlSource
            .fetch(&ctx)
            .await
            .unwrap_or_else(|e| panic!("yt-dl failed for {id}: {e:#}"));
        let probed = youtube::download::validate_audio(&audio.path, Some(*expected))
            .await
            .unwrap_or_else(|e| panic!("yt-dl validation failed for {id}: {e:#}"));
        assert!(
            (probed - expected).abs() <= expected * 0.05,
            "decoded duration {probed:.1}s did not match {expected:.1}s for {id}"
        );
        let converted = dlyt::audio::decode_to_44k_stereo_detailed(&audio.path)
            .unwrap_or_else(|e| panic!("conversion decode failed for {id}: {e:#}"));
        assert!(
            (converted.duration_seconds() - expected).abs() <= expected * 0.05,
            "converted duration {:.1}s did not match {expected:.1}s for {id}",
            converted.duration_seconds()
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
