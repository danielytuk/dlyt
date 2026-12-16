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
