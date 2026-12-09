use crate::model::{Artwork, Id3Version, OutputFormat, TrackMeta};
use anyhow::{Result, anyhow};
use id3::frame::{Comment, Content, ExtendedText, Lyrics, Picture, PictureType};
use id3::{Tag, TagLike, Version};
use metaflac::block::BlockType;
use metaflac::block::PictureType as FlacPictureType;
use std::path::Path;

pub fn write_tags(
    path: &Path,
    meta: &TrackMeta,
    format: OutputFormat,
    id3_version: Id3Version,
) -> Result<()> {
    match format {
        OutputFormat::Mp3 => write_id3_tags(path, meta, id3_version),
        OutputFormat::Flac => write_flac_tags(path, meta),
    }
}

pub fn write_id3_tags(path: &Path, meta: &TrackMeta, id3_version: Id3Version) -> Result<()> {
    let mut tag = Tag::new();

    set_text_if(&mut tag, "TIT2", &meta.title);
    set_text_if(&mut tag, "TPE1", &meta.artist);
    set_text_if(
        &mut tag,
        "TPE2",
        if meta.album_artist.is_empty() {
            &meta.artist
        } else {
            &meta.album_artist
        },
    );
    set_text_if(&mut tag, "TALB", &meta.album);
    set_text_if(&mut tag, "TCON", &meta.genre);
    set_text_if(&mut tag, "TCOM", &meta.composer);
    set_text_if(&mut tag, "TPUB", &meta.label);
    set_text_if(&mut tag, "TCOP", &meta.copyright);
    set_text_if(&mut tag, "TBPM", &meta.bpm);
    set_text_if(&mut tag, "TKEY", &meta.key);
    set_text_if(&mut tag, "TPE4", &meta.remixer);
    set_text_if(&mut tag, "TSRC", &meta.isrc);

    let year = extract_year(if meta.release_date.is_empty() {
        &meta.year
    } else {
        &meta.release_date
    });
    if !year.is_empty() {
        tag.set_text("TYER", &year);
    }
    match id3_version {
        Id3Version::V23 => {
            if !year.is_empty() {
                tag.set_text("TDRC", &year);
            }
        }
        Id3Version::V24 => {
            if !meta.release_date.is_empty() {
                tag.set_text("TDRC", normalize_date_v24(&meta.release_date));
            } else if !year.is_empty() {
                tag.set_text("TDRC", &year);
            }
        }
    }
    // Keep TYER for ID3v2.3 compatibility; ID3v2.4 uses TDRC. Remove conflicting frames per version.
    if id3_version == Id3Version::V24 {
        tag.remove("TYER");
    } else {
        tag.remove("TDRC");
    }

    if !meta.track_number.is_empty() {
        if let Ok(n) = meta
            .track_number
            .trim()
            .split('/')
            .next()
            .unwrap_or("")
            .parse::<u32>()
        {
            tag.set_track(n);
        } else {
            tag.set_text("TRCK", &meta.track_number);
        }
        if !meta.track_total.is_empty() {
            if let Ok(n) = meta.track_total.trim().parse::<u32>() {
                tag.set_total_tracks(n);
            }
        }
    } else if !meta.track_total.is_empty() {
        tag.set_text("TRCK", format!("/{}", meta.track_total));
    }

    if !meta.disc_number.is_empty() {
        if let Ok(n) = meta
            .disc_number
            .trim()
            .split('/')
            .next()
            .unwrap_or("")
            .parse::<u32>()
        {
            tag.set_disc(n);
        } else {
            tag.set_text("TPOS", &meta.disc_number);
        }
        if !meta.disc_total.is_empty() {
            if let Ok(n) = meta.disc_total.trim().parse::<u32>() {
                tag.set_total_discs(n);
            }
        }
    } else if !meta.disc_total.is_empty() {
        tag.set_text("TPOS", format!("/{}", meta.disc_total));
    }

    // Source and actual comment are separate.
    if !meta.source_url.is_empty() {
        add_comment(&mut tag, "Source", &meta.source_url);
        add_extended(&mut tag, "SOURCE", &meta.source);
        add_extended(&mut tag, "SOURCEURL", &meta.source_url);
    }
    if let Some(comment) = meta.extra_fields.get("comment").filter(|x| !x.is_empty()) {
        add_comment(&mut tag, "", comment);
    }

    if !meta.lyrics.is_empty() {
        tag.add_frame(Lyrics {
            lang: "eng".into(),
            description: String::new(),
            text: meta.lyrics.clone(),
        });
    }

    add_extended(&mut tag, "ARTISTS", &meta.artist);
    add_extended(
        &mut tag,
        "ALBUMARTIST",
        if meta.album_artist.is_empty() {
            &meta.artist
        } else {
            &meta.album_artist
        },
    );
    add_extended(&mut tag, "ISRC", &meta.isrc);
    add_extended(&mut tag, "TSRC", &meta.isrc);
    if !meta.release_date.is_empty() {
        add_extended(&mut tag, "RELEASEDATE", &meta.release_date);
    }
    if !meta.label.is_empty() {
        add_extended(&mut tag, "LABEL", &meta.label);
    }
    if !meta.composer.is_empty() {
        add_extended(&mut tag, "COMPOSER", &meta.composer);
    }
    if !meta.remixer.is_empty() {
        add_extended(&mut tag, "REMIXER", &meta.remixer);
    }
    if !meta.key.is_empty() {
        add_extended(&mut tag, "KEY", &meta.key);
    }
    if !meta.bpm.is_empty() {
        add_extended(&mut tag, "BPM", &meta.bpm);
    }

    for (k, v) in &meta.provider_ids {
        if v.is_empty() {
            continue;
        }
        let desc = match k.as_str() {
            "musicbrainz" | "musicbrainz_trackid" => "MusicBrainz Track Id",
            "musicbrainz_albumid" => "MusicBrainz Album Id",
            "musicbrainz_artistid" => "MusicBrainz Artist Id",
            "itunes" | "itunes_track_id" => "iTunes Track Id",
            "itunes_collection_id" => "iTunes Collection Id",
            "itunes_artist_id" => "iTunes Artist Id",
            "deezer" | "deezer_track_id" => "Deezer Track Id",
            "deezer_album_id" => "Deezer Album Id",
            "deezer_artist_id" => "Deezer Artist Id",
            "youtube" | "youtube_id" => "YouTube Id",
            "jiosaavn" | "jiosaavn_id" => "JioSaavn Id",
            _ => k.as_str(),
        };
        add_extended(&mut tag, desc, v);
    }
    for (k, v) in &meta.extra_fields {
        if !v.is_empty() && k != "comment" {
            add_extended(&mut tag, k, v);
        }
    }

    // Sort fields when provided by provider/user.
    for (key, frame) in [
        ("TITLESORT", "TSOT"),
        ("ARTISTSORT", "TSOP"),
        ("ALBUMSORT", "TSOA"),
        ("ALBUMARTISTSORT", "TSO2"),
        ("COMPOSERSORT", "TSOC"),
    ] {
        if let Some(v) = meta.extra_fields.get(key).filter(|x| !x.is_empty()) {
            tag.set_text(frame, v);
        }
    }

    if let Some(art) = &meta.artwork {
        if !art.data.is_empty() {
            add_artwork_id3(&mut tag, art);
        }
    }

    let version = match id3_version {
        Id3Version::V23 => Version::Id3v23,
        Id3Version::V24 => Version::Id3v24,
    };
    tag.write_to_path(path, version)
        .map_err(|e| anyhow!("failed writing ID3 tag: {e}"))?;
    Ok(())
}

fn set_text_if(tag: &mut Tag, frame: &str, value: &str) {
    if !value.trim().is_empty() {
        tag.set_text(frame, value.trim());
    }
}
fn add_comment(tag: &mut Tag, description: &str, text: &str) {
    if !text.is_empty() {
        tag.add_frame(Comment {
            lang: "eng".into(),
            description: description.into(),
            text: text.into(),
        });
    }
}
fn add_extended(tag: &mut Tag, description: &str, value: &str) {
    if !value.trim().is_empty() {
        tag.add_frame(ExtendedText {
            description: description.into(),
            value: value.into(),
        });
    }
}
fn add_artwork_id3(tag: &mut Tag, art: &Artwork) {
    tag.add_frame(Picture {
        mime_type: if art.mime_type.is_empty() {
            guess_mime(&art.data).into()
        } else {
            art.mime_type.clone()
        },
        picture_type: PictureType::CoverFront,
        description: "Cover".into(),
        data: art.data.clone(),
    });
}

fn extract_year(s: &str) -> String {
    s.chars()
        .take(4)
        .collect::<String>()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(4)
        .collect()
}
fn normalize_date_v24(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 10 && s.chars().take(4).all(|c| c.is_ascii_digit()) {
        s.chars().take(10).collect()
    } else if s.len() >= 4 {
        s.chars().take(4).collect()
    } else {
        s.to_string()
    }
}

pub fn write_flac_tags(path: &Path, meta: &TrackMeta) -> Result<()> {
    let mut tag =
        metaflac::Tag::read_from_path(path).map_err(|e| anyhow!("read FLAC tags: {e}"))?;
    tag.remove_blocks(BlockType::Picture);
    tag.remove_blocks(BlockType::VorbisComment);
    let mut set = |key: &str, value: &str| {
        if !value.trim().is_empty() {
            tag.set_vorbis(key, vec![value.trim().to_string()]);
        }
    };

    set("TITLE", &meta.title);
    set("ARTIST", &meta.artist);
    set(
        "ALBUMARTIST",
        if meta.album_artist.is_empty() {
            &meta.artist
        } else {
            &meta.album_artist
        },
    );
    set("ALBUM", &meta.album);
    let date = if meta.release_date.is_empty() {
        &meta.year
    } else {
        &meta.release_date
    };
    set("DATE", date);
    set("RELEASEDATE", &meta.release_date);
    set("ORIGINALDATE", &meta.release_date);
    set("GENRE", &meta.genre);
    set("TRACKNUMBER", &meta.track_number);
    set("TRACKTOTAL", &meta.track_total);
    set("TOTALTRACKS", &meta.track_total);
    set("DISCNUMBER", &meta.disc_number);
    set("DISCTOTAL", &meta.disc_total);
    set("TOTALDISCS", &meta.disc_total);
    set("COMPOSER", &meta.composer);
    set("LABEL", &meta.label);
    set("ORGANIZATION", &meta.label);
    set("COPYRIGHT", &meta.copyright);
    set("ISRC", &meta.isrc);
    set("BPM", &meta.bpm);
    set("KEY", &meta.key);
    set("REMIXER", &meta.remixer);
    set("LYRICS", &meta.lyrics);
    set("UNSYNCEDLYRICS", &meta.lyrics);
    set("SOURCE", &meta.source);
    set("SOURCEURL", &meta.source_url);
    set(
        "COMMENT",
        meta.extra_fields
            .get("comment")
            .map(String::as_str)
            .unwrap_or(""),
    );
    set("COMMENT_SOURCE", &meta.source_url);
    set(
        "TITLESORT",
        meta.extra_fields
            .get("TITLESORT")
            .map(String::as_str)
            .unwrap_or(""),
    );
    set(
        "ARTISTSORT",
        meta.extra_fields
            .get("ARTISTSORT")
            .map(String::as_str)
            .unwrap_or(""),
    );
    set(
        "ALBUMSORT",
        meta.extra_fields
            .get("ALBUMSORT")
            .map(String::as_str)
            .unwrap_or(""),
    );
    set(
        "ALBUMARTISTSORT",
        meta.extra_fields
            .get("ALBUMARTISTSORT")
            .map(String::as_str)
            .unwrap_or(""),
    );

    drop(set);
    let id_map = [
        ("musicbrainz", "MUSICBRAINZ_TRACKID"),
        ("musicbrainz_trackid", "MUSICBRAINZ_TRACKID"),
        ("musicbrainz_albumid", "MUSICBRAINZ_ALBUMID"),
        ("musicbrainz_artistid", "MUSICBRAINZ_ARTISTID"),
        ("musicbrainz_releasegroupid", "MUSICBRAINZ_RELEASEGROUPID"),
        ("itunes", "ITUNES_TRACK_ID"),
        ("itunes_track_id", "ITUNES_TRACK_ID"),
        ("itunes_collection_id", "ITUNES_COLLECTION_ID"),
        ("itunes_artist_id", "ITUNES_ARTIST_ID"),
        ("deezer", "DEEZER_TRACK_ID"),
        ("deezer_track_id", "DEEZER_TRACK_ID"),
        ("deezer_album_id", "DEEZER_ALBUM_ID"),
        ("deezer_artist_id", "DEEZER_ARTIST_ID"),
        ("youtube", "YOUTUBE_ID"),
        ("youtube_id", "YOUTUBE_ID"),
        ("jiosaavn", "JIOSAVN_ID"),
        ("jiosaavn_id", "JIOSAVN_ID"),
    ];
    for (src, dst) in id_map {
        if let Some(v) = meta.provider_ids.get(src).filter(|x| !x.is_empty()) {
            tag.set_vorbis(dst, vec![v.clone()]);
        }
    }
    for (k, v) in &meta.extra_fields {
        if !v.is_empty() {
            tag.set_vorbis(k, vec![v.clone()]);
        }
    }

    if let Some(art) = &meta.artwork {
        if !art.data.is_empty() {
            tag.add_picture(
                if art.mime_type.is_empty() {
                    guess_mime(&art.data).into()
                } else {
                    art.mime_type.clone()
                },
                FlacPictureType::CoverFront,
                art.data.clone(),
            );
        }
    }
    tag.save().map_err(|e| anyhow!("write FLAC tags: {e}"))?;
    Ok(())
}

pub fn guess_mime(data: &[u8]) -> &'static str {
    if data.starts_with(b"\xFF\xD8\xFF") {
        "image/jpeg"
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if data.starts_with(b"RIFF") {
        "image/webp"
    } else if data.starts_with(b"GIF8") {
        "image/gif"
    } else {
        "image/jpeg"
    }
}

pub fn artwork_from_bytes(
    data: Vec<u8>,
    source_url: String,
    provider: Option<crate::model::Provider>,
) -> Artwork {
    let mime_type = guess_mime(&data).to_string();
    Artwork {
        data,
        mime_type,
        source_url,
        provider,
    }
}

// Compile-time check that Content remains available for future custom frames.
#[allow(dead_code)]
fn _content(c: Content) -> Content {
    c
}
