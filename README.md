# DLYT

**DLYT** is a lightweight native-Rust YouTube/music downloader, converter, metadata matcher, and tagger. It builds a single `dlyt` binary; no Python, FFmpeg, FFprobe, yt-dlp, Deno, WebView, or other external runtime tools are required.

> Only download publicly accessible or explicitly authorized content. DLYT does not bypass login, age restrictions, access controls, DRM, copyright protection, or other restrictions.

## Status

This repository contains a native Rust rewrite scaffold and working core pipeline. Native YouTube audio retrieval, ordered public fallbacks, MP3/FLAC rendering, ID3v2.3/ID3v2.4, FLAC/Vorbis tagging, Shazam + tiered providers, matching/merge, review, conservative learning, playlist checkpointing, and checksummed updating are implemented. Real provider/network/platform verification remains required; see `NOTICE` for provenance.

## Build

```sh
cargo build --release
```

Default features include Slint GUI, Shazam, native YouTube, MP3 (LAME), FLAC, YouTube Music, and updater. No runtime downloads are performed.

Linux builds need the usual Slint/winit native development libraries for your distribution (for example X11/Wayland, xkbcommon, fonts, and GL/Vulkan according to renderer/backend selection); no FFmpeg is needed. MP3 uses statically/bundled LAME where supported; FLAC is pure Rust. A C compiler is required by `mp3lame-sys` when the MP3 feature is enabled. See Slint’s current Linux requirements for your pinned version.

Feature builds:

```sh
cargo build --release --no-default-features --features mp3,flac,youtube,shazam
cargo check --no-default-features
```

## CLI

```text
dlyt download URL [--format mp3|flac] [--output DIR] [--playlist|--single]
      [--jobs 1..4] [--id3-version id3v23|id3v24]
      [--review] [--no-metadata] [--skip-existing] [--resume] [--retry-failed]
      [--checkpoint FILE]
dlyt convert INPUT [--format mp3|flac] [--output DIR] [--no-metadata]
dlyt metadata URL
dlyt tag FILE [--title ...] [--artist ...] [--album ...] [--artwork COVER.jpg] ...
dlyt learning list|show|reset|export
dlyt update [--check]
dlyt gui
dlyt doctor
```

### Single videos, shorts, playlists

YouTube watch, `youtu.be`, shorts, and playlist links are recognized. A playlist link asks for explicit `--playlist` or `--single`; `--single` removes playlist-oriented query parameters. `--playlist` processes entries in stable source order with bounded parallelism, per-track results/errors, cancellation, `.dlyt-checkpoint.json`, `--resume`, `--retry-failed`, `--skip-existing`, stable `NN` prefixes, unique output names, and real album/track numbering when known (playlist order is fallback only).

Playlist output goes to `Downloads/<Playlist>` by default, or `<output>/<Playlist>`. One output directory can be shared safely; output reservations and atomic finalization prevent accidental overwrites. Partial/failed tracks do not erase completed tracks.

## Metadata

Every track first submits audio to **Shazam**. Provider fallback order is:

1. Shazam
2. iTunes / Apple
3. MusicBrainz
4. Deezer
5. YouTube Music
6. JioSaavn

Additional providers can implement `providers::MetadataProvider`. A provider is queried only when Shazam/provider results have no match or current match confidence `< 0.80`. Querying stops at `>= 0.80`, exact hard identity, two independent matching sources, duplicate work, or providers exhausted. Candidate retrieval, normalization, version/contradiction checks, match margin, source hints, field matching, provider reliability, corroboration, conflicts, incomplete candidates, per-field provenance, artwork, lyrics, IDs, and extra supported fields are preserved.

### Confidence tiers

| Tier | Confidence / evidence |
|---|---|
| No match | no usable result |
| Weak | fuzzy/source-only or contradictory partial result |
| Partial | title/artist or core match needing corroboration |
| Confident | match score `>= 0.80`, no blocking conflict |
| Verified | hard ID or independent agreement, usually `>= 0.95` |

Confidence `0.80` currently controls **querying + auto-fill**, not per-field 0.80 requirements. The implemented weights are a conservative heuristic starting point; calibration against confirmed/rejected real-world matches remains required. Unknown fields remain empty; DLYT never invents missing titles, artists, albums, releases, lyrics, artwork, composer, label, copyright, BPM, key, remixer, ISRC, track/disc data, source/provider IDs, or extra fields. Conflicting optional fields can remain unset/reviewed while confident core fields proceed. Blocking core contradictions cap confidence. Current explicit user edits take precedence.

### Editable hybrid review

`--review` prints original/parsed source hints, ranked complete + incomplete candidates, per-field values, score breakdowns, evidence tier, provenance/conflicts, artwork availability, provider/source choice, and match margin. Choose a candidate, source-hint incomplete candidate, reject, skip, or cancel; edit title, artist, album artist, album, release date/year, genre, track/disc numbers + totals, composer, label, copyright, BPM, key, remixer, ISRC, lyrics, source, extra comment, and supported source/provider fields. Confirmed corrections are learned locally; unreviewed automatic output is not treated as confirmation.

The Slint GUI provides download, FLAC/MP3, ID3v2.3/ID3v2.4, playlist, review request, output, skip-existing, resume, no-metadata, cancellation, progress, diagnostics, and jobs controls where exposed; detailed field editing is currently complete in CLI review.

### Conservative adaptive learning

Learning is local, scoped, bounded, inspectable, and resettable. Confirmed corrections can adjust provider/field reliability, match margin, artist alias/spelling, album/title cleanup, artist/album/provider preferences, and scoped confirmed values. Learned adjustment is bounded (`±0.05`) and cannot create evidence, erase blocking conflicts, force `0.80`, or override explicit user input. Scope keys include artist, album, source type, provider, field, original/corrected value, and confirmation count.

```sh
dlyt learning list
dlyt learning export
dlyt learning reset
```

Storage: `$DLYT_DATA_DIR/learning.json`, or `~/.dlyt/learning.json`. No secrets are stored.

## Output tagging

### MP3

- Stereo 44.1 kHz 128 kbps LAME MP3
- ID3v2.3 or ID3v2.4 (`id3` / `id3v24` CLI values are `id3v23` / `id3v24`; GUI offers ID3v2.3 / ID3v2.4)
- Core `TIT2`, `TPE1`, `TPE2`, `TALB`, `TRCK`, `TPOS`, `TCON`, `TYER`/`TDRC`, `TDRC`, `TSRC`, `COMM`, `APIC`, `TXXX`, `USLT`
- Composer, label, copyright, BPM/key, remixer, ISRC, source/source URL, sort fields, provider IDs, extra supported fields, release date, totals
- APIC embedded artwork (JPEG/PNG/WebP/GIF when supported); no image recompression is claimed
- `SOURCE`, `SOURCEURL`, `COMMENT_SOURCE` + `SOURCEURL`, actual comment separate from source URL
- Source URL preserved in `COMM` `Source` and `SOURCEURL`; `TXXX` `SOURCE`, `SOURCEURL`, `ISRC`, `TSRC`, `ARTISTS`, `ALBUMARTIST`, `RELEASEDATE`, `LABEL`, `COMPOSER`, `REMIXER`, `KEY`, `BPM`, provider IDs, extras

### FLAC

- Lossless 44.1 kHz stereo 16-bit FLAC encoding (native resampling; source-rate lossless preservation is not claimed)
- Vorbis `TITLE`, `ARTIST`, `ALBUMARTIST`, `ALBUM`, `DATE`, `RELEASEDATE`, `GENRE`, `TRACKNUMBER`, `TRACKTOTAL`, `TOTALTRACKS`, `DISCNUMBER`, `DISCTOTAL`, `TOTALDISCS`, `COMPOSER`, `LABEL`, `ORGANIZATION`, `COPYRIGHT`, `ISRC`, `BPM`, `KEY`, `REMIXER`, `LYRICS`, `SOURCE`, `SOURCEURL`, `COMMENT`, sort fields, provider IDs, extras
- Front-cover picture blocks; source artwork bytes embedded where retrievable; artwork failure is nonfatal
- ID3 version flags affect MP3 only; FLAC uses Vorbis comments + Picture

Output naming: `Artist - Title`, `NN Artist - Title`, sanitized invalid characters, case-preserving unique names, `name (2)`, `name (3)`, etc. Playlist `NN` width is at least 2 or `digits(total)`. Source `Artist - Title`, `Artist - Title - Remix`, etc. version details remain in title. Final rendering uses a temporary file + atomic rename; tag failures don’t leave a falsely completed output.

## Updater

`dlyt update` checks `https://github.com/danielytuk/dlyt`, stable `vX.Y.Z`, semver ordering, raw per-platform binaries, `SHA256SUMS`, exactly one checksum per asset, SHA-256 verification, atomic `self_replace`, restart, temporary cleanup, offline nonfatal checks, read-only/package-manager installs, explicit disable (`DLYT_DISABLE_UPDATER`, `DLYT_PACKAGE_MANAGED`), and leaves current version intact on failure. `dlyt update --check` checks only.

Assets:

```text
dlyt-x86_64-pc-windows-msvc.exe
dlyt-aarch64-pc-windows-msvc.exe
dlyt-x86_64-unknown-linux-gnu
dlyt-aarch64-unknown-linux-gnu
```

## Single instance

GUI builds can use `single-instance`; application scope uses DLYT data directory + locking. CLI `dlyt` remains usable concurrently. (Packaging may add a platform mutex named `DLYT_SINGLE_INSTANCE`.)

## Known limitations in this build

- Decoded stereo PCM is currently held in memory before rendering; no full WAV/temporary PCM file is written, but fully streaming bounded-memory encoding is not claimed.
- YouTube native retrieval, Piped, Invidious, Shazam, all external providers, artwork, and live updates require successful network/provider tests; blocked/rate-limited sources report diagnostics instead of bypassing restrictions.
- Shazam uses native SongRec signatures; byte-for-byte cross-implementation parity and real-world match calibration are not claimed without fixtures.
- Scoring weights are conservative heuristics; confidence `0.80` is a query/auto-fill policy, not a measured probability without calibration.
- Full GUI launch, atomic updater replacement/restart, all target OS/architecture builds, and actual `vX.Y.Z` GitHub release publication require environment verification.
- Original `main.py` is retained temporarily for migration reference; `icon.ico` is retained for packaging.

## Legal / licensing

GPL-3.0-or-later. See `LICENSE`. `NOTICE` lists attribution. No copyrighted/protected/DRM content can be downloaded; no access-control or DRM bypass.
