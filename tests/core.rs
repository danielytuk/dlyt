use dlyt::*;

#[test]
fn youtube_title_parsing_and_cleanup() {
    let (a, t) = matching::parse_youtube_title("Tally Hall - Greener (Official Video)");
    assert_eq!(a, "Tally Hall");
    assert_eq!(t, "Greener");
    assert_eq!(matching::clean_album_name("Greener - Single"), "Greener");
}
#[test]
fn sanitize_and_unique_names() {
    assert_eq!(matching::sanitize_filename("a<b>:c?*"), "a_b_c_");
    let dir = std::env::temp_dir().join(format!("dlyt-test-{}", uuid::Uuid::new_v4()));
    let p = matching::unique_path(&dir, "Artist - Title", "mp3").unwrap();
    std::fs::write(&p, b"").unwrap();
    let p2 = matching::unique_path(&dir, "Artist - Title", "mp3").unwrap();
    assert!(p2.ends_with("Artist - Title (2).mp3"));
    let _ = std::fs::remove_dir_all(dir);
}
#[test]
fn playlist_prefix_width() {
    let m = model::TrackMeta {
        artist: "A".into(),
        title: "T".into(),
        ..Default::default()
    };
    assert_eq!(m.output_stem(Some(1), Some(12)), "01 A - T");
    assert_eq!(m.output_stem(Some(1), Some(120)), "001 A - T");
}
#[test]
fn provider_order_and_threshold() {
    assert_eq!(
        providers::PROVIDER_ORDER,
        &[
            model::Provider::Shazam,
            model::Provider::ITunes,
            model::Provider::MusicBrainz,
            model::Provider::Deezer,
            model::Provider::YouTubeMusic,
            model::Provider::JioSaavn
        ]
    );
    assert_eq!(model::CONFIDENCE_THRESHOLD, 0.80);
    assert_eq!(model::MAX_PLAYLIST_JOBS, 4);
}
#[test]
fn confident_candidate_can_stop_querying() {
    let hints = hints();
    let mut m = model::TrackMeta::new(model::Provider::Shazam);
    m.title = "Greener".into();
    m.artist = "Tally Hall".into();
    m.album = "Marvin's Marvelous Mechanical Museum".into();
    m.album_artist = m.artist.clone();
    m.extra_fields
        .insert("duration_seconds".into(), "180".into());
    let scored = scoring::score_candidates(vec![m], &hints);
    assert!(
        scored[0].score.match_confidence >= 0.80,
        "score={scored:#?}"
    );
    assert!(scored[0].score.blocking_conflicts.is_empty());
}
#[test]
fn version_contradiction_blocks_match() {
    let hints = hints();
    let mut m = model::TrackMeta::new(model::Provider::ITunes);
    m.title = "Greener (Remix)".into();
    m.artist = "Tally Hall".into();
    m.album = "x".into();
    let scored = scoring::score_candidates(vec![m], &hints);
    assert!(scored[0].score.match_confidence < 0.80);
}
#[test]
fn independent_agreement_merges_without_overwriting_conflicts() {
    let hints = hints();
    let mut a = model::TrackMeta::new(model::Provider::Shazam);
    a.title = "Greener".into();
    a.artist = "Tally Hall".into();
    a.album = "Marvin's Marvelous Mechanical Museum".into();
    let mut b = model::TrackMeta::new(model::Provider::ITunes);
    b.title = a.title.clone();
    b.artist = a.artist.clone();
    b.album = a.album.clone();
    b.release_date = "2005".into();
    let scored = scoring::score_candidates(vec![a, b], &hints);
    assert!(
        scoring::has_two_independent_source_agreement(&scored),
        "scored={scored:#?}"
    );
    assert!(scored[0].score.match_confidence >= 0.80);
}
#[test]
fn unknown_fields_are_not_invented() {
    let m = model::TrackMeta {
        title: "x".into(),
        artist: "y".into(),
        ..Default::default()
    };
    assert!(m.album.is_empty());
    assert!(m.composer.is_empty());
    assert!(m.lyrics.is_empty());
    assert!(m.artwork.is_none());
}
#[test]
fn itunes_field_mapping_is_preserved() {
    let v = serde_json::json!({"trackName":"T","artistName":"A","collectionName":"Album - Single","trackId":1,"collectionId":2,"artistId":3,"trackNumber":4,"trackCount":5,"discNumber":1,"discCount":2,"releaseDate":"2020-01-02T00:00:00Z","primaryGenreName":"Rock","trackTimeMillis":123000,"trackExplicitness":"cleaned","artworkUrl100":"https://is1-ssl.mzstatic.com/image/thumb/X/100x100bb.jpg","trackViewUrl":"https://music.apple.com/x","collectionViewUrl":"https://music.apple.com/a","copyright":"C"});
    let m = providers::itunes::meta_from_itunes_item(&v);
    assert_eq!(m.title, "T");
    assert_eq!(m.track_total, "5");
    assert_eq!(m.disc_total, "2");
    assert_eq!(m.album, "Album");
    assert!(m.artwork_url.contains("1200x1200bb"));
    assert_eq!(m.extra_fields.get("trackTimeMillis").unwrap(), "123000");
    assert_eq!(m.copyright, "C");
}
#[test]
fn jiosaavn_artwork_and_unescape() {
    assert_eq!(
        providers::jiosaavn::upgrade_jiosaavn_artwork("http://x/50x50.jpg"),
        "https://x/500x500.jpg"
    );
    assert_eq!(providers::jiosaavn::html_unescape("a&amp;b"), "a&b");
}
#[test]
fn checksummed_updater_requires_one_matching_sha256() {
    let hash = "a".repeat(64);
    let sums = format!("{hash}  dlyt-x86_64-unknown-linux-gnu\n");
    assert_eq!(
        updater::checksum_for_asset(&sums, "dlyt-x86_64-unknown-linux-gnu"),
        Some(hash.clone())
    );
    assert_eq!(
        updater::checksum_for_asset(
            &format!("{sums}{hash}  dlyt-x86_64-unknown-linux-gnu\n"),
            "dlyt-x86_64-unknown-linux-gnu"
        ),
        None
    );
    assert_eq!(updater::checksum_for_asset(&sums, "missing"), None);
}
#[test]
fn learning_is_bounded_and_resettable() {
    let root = std::env::temp_dir().join(format!("dlyt-learn-{}", uuid::Uuid::new_v4()));
    unsafe {
        std::env::set_var("DLYT_DATA_DIR", &root);
    }
    let original = model::TrackMeta::new(model::Provider::ITunes);
    let mut confirmed = original.clone();
    confirmed.title = "Correct".into();
    learning::record_confirmed_correction(&original, &confirmed, &hints()).unwrap();
    assert!(!learning::load().corrections.is_empty());
    let m = model::TrackMeta::new(model::Provider::ITunes);
    let a = learning::adjustment_for(&m, &hints(), &learning::load());
    assert!((-0.05..=0.05).contains(&a));
    learning::reset().unwrap();
    assert!(learning::load().corrections.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

fn hints() -> model::SourceHints {
    let (artist, title) = matching::parse_youtube_title("Tally Hall - Greener");
    model::SourceHints {
        raw_title: "Tally Hall - Greener".into(),
        parsed_artist: artist,
        parsed_title: title,
        channel: "Tally Hall".into(),
        duration_seconds: Some(180.0),
        source_url: "https://www.youtube.com/watch?v=abcdef".into(),
        source_id: "abcdef".into(),
        ..Default::default()
    }
}

#[test]
fn watch_url_with_playlist_is_detected_and_can_be_stripped() {
    let url = "https://www.youtube.com/watch?v=_oTcq5zJCk0&list=PL7tBPYQzCjeLvXv-s1fCCd5UHOTEITeBX&pp=0gcJCZEGa94AFGB0";
    let intent = youtube::classify_youtube_url(url);
    assert!(intent.is_playlist);
    assert!(intent.has_list_param);
    assert!(youtube::playlist_choice_needed(url));
    assert_eq!(youtube::extract_youtube_id(url), "_oTcq5zJCk0");
    assert_eq!(
        youtube::extract_playlist_id(url),
        "PL7tBPYQzCjeLvXv-s1fCCd5UHOTEITeBX"
    );
    let single = youtube::strip_playlist_from_watch_url(url);
    assert!(single.contains("v=_oTcq5zJCk0"));
    assert!(!single.contains("list="));
    assert_eq!(youtube::extract_youtube_id(&single), "_oTcq5zJCk0");

    let playlist_only = "https://www.youtube.com/playlist?list=PL7tBPYQzCjeLvXv-s1fCCd5UHOTEITeBX";
    let intent = youtube::classify_youtube_url(playlist_only);
    assert!(intent.is_playlist);
    assert!(youtube::extract_youtube_id(playlist_only).is_empty());
    assert!(!youtube::playlist_choice_needed(playlist_only));

    let single_only = "https://www.youtube.com/watch?v=YcVPnX-nML4";
    assert!(!youtube::classify_youtube_url(single_only).is_playlist);
    assert!(!youtube::playlist_choice_needed(single_only));
}
