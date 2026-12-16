#[cfg(all(feature = "mp3", feature = "flac"))]
#[test]
fn generated_audio_mp3_flac_and_tags_roundtrip() {
    let root = std::env::temp_dir().join(format!("dlyt-audio-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let wav = root.join("input.wav");
    dlyt::audio::generated_test_wav(&wav, 1, 440.0).unwrap();
    let samples = dlyt::audio::decode_to_44k_stereo(&wav).unwrap();
    assert!(samples.len() > 1000);
    let sample_count = samples.len();
    let stereo = samples;
    let mut meta = dlyt::model::TrackMeta::new(dlyt::model::Provider::User);
    meta.title = "Title".into();
    meta.artist = "Artist".into();
    meta.album = "Album".into();
    meta.album_artist = "Artist".into();
    meta.release_date = "2024-01-02".into();
    meta.year = "2024".into();
    meta.genre = "Test".into();
    meta.track_number = "1".into();
    meta.track_total = "2".into();
    meta.disc_number = "1".into();
    meta.disc_total = "1".into();
    meta.isrc = "USRC17607839".into();
    meta.composer = "Composer".into();
    meta.label = "Label".into();
    meta.copyright = "Copyright".into();
    meta.bpm = "120".into();
    meta.key = "C".into();
    meta.remixer = "Remixer".into();
    meta.lyrics = "Lyrics".into();
    meta.source_url = "https://example.invalid/source".into();
    meta.provider_ids.insert(
        "musicbrainz".into(),
        "00000000-0000-0000-0000-000000000000".into(),
    );
    meta.extra_fields.insert("CUSTOM".into(), "extra".into());
    meta.artwork = Some(dlyt::model::Artwork {
        data: tiny_jpeg(),
        mime_type: "image/jpeg".into(),
        source_url: String::new(),
        provider: None,
    });

    let mp3 = root.join("out.mp3");
    dlyt::audio::encode_mp3(&stereo, &mp3).unwrap();
    dlyt::tagging::write_tags(
        &mp3,
        &meta,
        dlyt::model::OutputFormat::Mp3,
        dlyt::model::Id3Version::V23,
    )
    .unwrap();
    let tag = id3::Tag::read_from_path(&mp3).unwrap();
    use id3::TagLike;
    assert_eq!(tag.title(), Some("Title"));
    assert_eq!(tag.artist(), Some("Artist"));
    assert_eq!(tag.album(), Some("Album"));
    assert_eq!(tag.album_artist(), Some("Artist"));
    assert_eq!(tag.track(), Some(1));
    assert_eq!(tag.total_tracks(), Some(2));
    assert_eq!(tag.disc(), Some(1));
    assert_eq!(tag.total_discs(), Some(1));
    assert_eq!(tag.genre(), Some("Test"));
    assert_eq!(tag.year(), Some(2024));
    assert!(tag.pictures().count() > 0);
    let decoded_mp3 = dlyt::audio::decode_to_44k_stereo(&mp3).unwrap();
    assert!(!decoded_mp3.is_empty());
    let _ = sample_count;

    let mp3v4 = root.join("out-v4.mp3");
    dlyt::audio::encode_mp3(&stereo, &mp3v4).unwrap();
    dlyt::tagging::write_tags(
        &mp3v4,
        &meta,
        dlyt::model::OutputFormat::Mp3,
        dlyt::model::Id3Version::V24,
    )
    .unwrap();
    let _ = id3::Tag::read_from_path(&mp3v4).unwrap();

    let flac = root.join("out.flac");
    dlyt::audio::encode_flac(&stereo, &flac).unwrap();
    dlyt::tagging::write_tags(
        &flac,
        &meta,
        dlyt::model::OutputFormat::Flac,
        dlyt::model::Id3Version::V23,
    )
    .unwrap();
    let tag = metaflac::Tag::read_from_path(&flac).unwrap();
    let vc = tag.vorbis_comments().unwrap();
    let get = |k: &str| {
        vc.comments
            .get(k)
            .and_then(|x| x.first())
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(get("TITLE"), "Title");
    assert_eq!(get("ARTIST"), "Artist");
    assert_eq!(get("ALBUMARTIST"), "Artist");
    assert_eq!(get("ALBUM"), "Album");
    assert_eq!(get("TRACKNUMBER"), "1");
    assert_eq!(get("TRACKTOTAL"), "2");
    assert_eq!(get("ISRC"), "USRC17607839");
    assert_eq!(get("CUSTOM"), "extra");
    assert!(tag.pictures().count() > 0);
    let decoded_flac = dlyt::audio::decode_to_44k_stereo(&flac).unwrap_or_else(|e| panic!("{e:#}"));
    assert!(!decoded_flac.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(all(feature = "mp3", feature = "flac"))]
fn tiny_jpeg() -> Vec<u8> {
    // Container bytes for embedding test; image validity isn't required by tag writer.
    vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0,
        0xFF, 0xD9,
    ]
}
