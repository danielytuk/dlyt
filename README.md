# DLYT

DLYT is a lightweight native-Rust YouTube/music downloader, converter, metadata matcher, and tagger. It ships as a single `dlyt` binary: no Python, FFmpeg, FFprobe, yt-dlp, Deno, WARP, or other external runtime tools are required by the default build.

> Only download publicly accessible content or content you are authorized to download. DLYT does not bypass login, age restrictions, access controls, DRM, or copyright protection.

## Download

Prebuilt releases include the GUI and all features. Choose the file for your computer:

| Platform | File |
| --- | --- |
| Windows x64 (most PCs) | `DLYT-Windows-x64.exe` |
| Windows on ARM64 (Snapdragon, some Surface devices) | `DLYT-Windows-ARM64.exe` |
| Linux x64 (most PCs) | `DLYT-Linux-x64` |
| Linux on ARM64 (Raspberry Pi, ARM servers) | `DLYT-Linux-ARM64` |

See the [latest release](https://github.com/danielytuk/dlyt/releases/latest). `SHA256SUMS` contains checksums for verifying downloads.

## Build

```sh
cargo build --release
```

The binary is `target/release/dlyt` (`dlyt.exe` on Windows).

Default features are `gui`, `shazam`, `youtube`, `mp3`, `flac`, `updater`, and `youtube-music`. Linux GUI and test builds need the usual Slint/winit development libraries (for example `pkg-config`, `libxkbcommon-dev`, `libwayland-dev`, `libx11-dev`, `libxcb*-dev`, `libfontconfig1-dev`, `libfreetype-dev`, `libssl-dev`, and `libclang-dev`). Enabling `mp3` requires a C compiler for `mp3lame-sys`.

Builds without the GUI:

```sh
cargo build --release --no-default-features --features mp3,flac,youtube,shazam
cargo check --all-targets --no-default-features
```

Run `dlyt doctor` to print the compiled features, data directory, component status, and source ladder.

## Acquisition fallback

DLYT tries sources in order until one returns validated, complete, full-length audio:

1. Native YouTube InnerTube (`VISIONOS` → `IOS_PRODUCER`)
2. Optional external `yt-dlp` (only with `--ytdlp` / `DLYT_YTDLP`)
3. Configured Invidious-compatible endpoint (`DLYT_TUBEHAUS_URL`, `DLYT_INVIDIOUS_URL`, or `DLYT_SELFHOSTED_URL`)
4. `yt-dl` (public `https://yt.gifted.co.ke` testing instance by default, or `DLYT_YTDL_URL`)
5. TubeOffline / ivigo
6. Invidious public instances
7. Piped public instances
8. Samplecut (only when `DLYT_SAMPLECUT_KEY` is set)
9. GenDownload
10. Opt-in music-catalog substitute (only with `--allow-catalog`)

All working public mirrors are enabled by default; a failed, invalid, or timed-out source falls through to the next one. Every accepted file is decoded and checked for truncation, corruption, and wrong-speed duration before tagging. The public `yt-dl` testing instance is rate-limited to 20 requests per minute per IP and asks regular users to self-host; set `DLYT_YTDL_URL` to your own `yt-dl` server for regular use.

## Quick start

```sh
dlyt doctor
dlyt download "https://www.youtube.com/watch?v=VIDEO_ID"
dlyt gui
```

Running `dlyt` with no arguments launches the GUI when the `gui` feature is compiled.

The GUI is a single fixed-size two-column window: paste a YouTube link on the left and the download starts automatically, with up to two downloads running at once. More links can be pasted and queued while downloads run; each queued item shows its own progress and has Cancel/Retry/Open actions. Selecting a playlist link or a track that needs a metadata check shows the track checklist or review form in the right-hand panel — no separate popup windows. A watch link that also carries a playlist parameter asks whether to download just that video or choose tracks from the whole playlist; a playlist-only link (`/playlist?list=…`) opens the track checklist directly.

## Common tasks

### Download a video or short

```sh
dlyt download "https://www.youtube.com/watch?v=VIDEO_ID"
dlyt download "https://www.youtube.com/shorts/SHORT_ID" --format flac --output ./Music
dlyt download "https://youtu.be/VIDEO_ID" --no-metadata
dlyt download "https://www.youtube.com/watch?v=VIDEO_ID" --review
```

Useful download flags:

| Flag | Effect |
|---|---|
| `-f, --format mp3\|flac` | Output format (default `mp3`). |
| `-o, --output DIR` | Output directory (default `Downloads/- YT Downloads -`, or `DLYT_DOWNLOADS`). Explicit `--output`/`DLYT_DOWNLOADS` values are used directly. |
| `--id3-version id3v23\|id3v24` | MP3 ID3 tag version (default `id3v23`). FLAC uses Vorbis comments. |
| `--no-metadata` | Skip Shazam/provider lookup and use the parsed YouTube title/channel. |
| `--skip-existing` | Skip a track when its target output file already exists. |
| `--checkpoint FILE` | Use a custom playlist checkpoint path. |
| `--cookies FILE` / `--proxy URL` | Optional cookie file / HTTP(S) or SOCKS proxy. |
| `--ytdlp` | Allow an installed external yt-dlp as a fallback engine. |
| `--allow-catalog` | Allow the opt-in music-catalog substitute recording as a last resort. |
| `--download-budget SECS` | Total download time budget per track (default `90`). |

### Playlists

A playlist link asks whether to download the whole playlist or only the current track when the link contains both video and list parameters. Choose explicitly in scripts with `--playlist` or `--single`.

```sh
dlyt download "https://www.youtube.com/playlist?list=PLAYLIST_ID" --playlist --jobs 4
dlyt download "https://www.youtube.com/watch?v=VIDEO_ID&list=PLAYLIST_ID" --single
dlyt download "https://www.youtube.com/playlist?list=PLAYLIST_ID" --playlist --resume
dlyt download "https://www.youtube.com/playlist?list=PLAYLIST_ID" --playlist --retry-failed
```

Playlist behavior:

- Up to 4 tracks run concurrently (`--jobs 1..4`, default `1`); results keep stable playlist order.
- Output goes to `Downloads/- YT Downloads -/<Playlist>/` by default, or `<output>/<Playlist>/` when `-o`/`DLYT_DOWNLOADS` is set.
- Completed tracks are recorded in `.dlyt-checkpoint.json` in that folder, or in `--checkpoint FILE`.
- `--resume` reloads the checkpoint and skips completed tracks whose output file still exists, plus skipped tracks.
- `--retry-failed` keeps completed/skipped entries and retries failed or pending ones.
- Failed tracks do not delete completed outputs. Temporary work directories are cleaned up.

### Metadata preview

```sh
dlyt download "https://www.youtube.com/watch?v=VIDEO_ID" --help
dlyt metadata "https://www.youtube.com/watch?v=VIDEO_ID"
```

`dlyt metadata URL` downloads/decodes the audio, prints diagnostics and ranked candidates, and does not render an output file.

### Convert a local file

```sh
dlyt convert song.wav --format mp3 --output ./out
dlyt convert existing.flac --format mp3 --id3-version id3v24
dlyt convert song.wav --no-metadata
```

`convert` decodes the input, optionally runs the metadata pipeline (Shazam first), encodes the selected format, and writes tags. The default output directory is the input file's directory.

### Edit tags

```sh
dlyt tag track.mp3 --title "Title" --artist "Artist" --album "Album"
dlyt tag track.flac --genre "Rock" --track-total 12 --artwork cover.jpg
```

Only supplied fields change; existing supported tags are read first. MP3 supports ID3v2.3/ID3v2.4, and FLAC supports Vorbis comments plus embedded front-cover artwork.

### Learning data

```sh
dlyt learning list
dlyt learning show
dlyt learning export
dlyt learning reset
```

Confirmed corrections from review are stored in `DLYT_DATA_DIR/learning.json` (default `~/.dlyt/learning.json`). Learning is bounded, scoped to matching context, and adjustable confidence is limited so it cannot invent evidence or override blocking conflicts.

### Updates

```sh
dlyt update --check
dlyt update
dlyt update --repo-owner OWNER --repo-name REPO
```

`dlyt update` refreshes optional component caches, then checks stable `vX.Y.Z` GitHub releases. Installation downloads the matching raw platform binary and `SHA256SUMS`, requires exactly one valid matching SHA-256 entry, verifies it, and atomically replaces/restarts the executable. `--check` only reports status. Offline checks are nonfatal; read-only or package-manager-managed installations are left untouched.

## Metadata behavior

Every track with metadata enabled submits audio to **Shazam first**. Secondary providers run only when Shazam is unavailable/errors or its result is not yet a confident match, and they query the parsed YouTube title/artist (the YouTube title is the final fallback source):

1. Shazam (audio recognition)
2. iTunes / Apple
3. MusicBrainz
4. Deezer
5. YouTube Music
6. JioSaavn

A match auto-fills when confidence is at least `0.80` with no blocking conflicts. Querying stops early on a confident match, hard identity match, or two independent agreeing sources. Duplicate work may reuse prior metadata for identical tracks, but Shazam is still submitted first and cached metadata is only reused when it agrees with the fresh Shazam result.

DLYT never invents unknown fields. Conflicting version/identity evidence blocks or lowers confidence; explicit user edits in review take precedence. Artwork and lyrics lookups for a selected candidate run concurrently and are nonfatal. Shazam or provider failures are reported in diagnostics without stopping title-based fallback.

Review mode (`--review`, or the GUI when confirmation is needed) shows ranked candidates, scores, provenance, conflicts, and editable fields. Confirmed corrections feed the local learning store; automatic unreviewed matches are not treated as confirmations. When the source title declares a remix/version with no direct provider match, a candidate derived from a confident original-song match is used instead: version suffix and remixer come from the source, descriptive metadata is inherited, and the original recording's ISRC/provider IDs and album/track numbers are cleared so they are not wrongly copied onto the remix.

## Outputs and checkpoints

- Filenames use `Artist - Title` with invalid characters sanitized; collisions get `(2)`, `(3)`, and so on.
- Playlist tracks add a zero-padded index prefix such as `01 Artist - Title`, using at least two digits or the width of the playlist total.
- Audio is never level-altered: samples are decoded once at their native sample rate and channel count, with no clamping, normalising or volume change. When the downloaded audio already matches the requested format it is copied byte-for-byte (only tags are rewritten); otherwise it is encoded from those native samples.
- MP3 output is 320 kbps LAME MP3 (native sample rate, mono or stereo as downloaded) with ID3v2.3 or ID3v2.4 tags.
- FLAC output is lossless FLAC at the native sample rate and channel count (24-bit when the source is 24-bit or deeper, otherwise 16-bit) with Vorbis comments and embedded artwork.
- Source URLs, provider IDs, extra supported fields, artwork, and lyrics are preserved where provided.
- Rendering writes to a temporary file in the output directory and atomically renames it into place, so a failed tag/encode step does not leave a falsely completed output.
- Checkpoint saves use unique temporary files and atomic rename; the playlist serializes writes so concurrent tracks do not corrupt `.dlyt-checkpoint.json`.

## Configuration

Environment variables are optional:

| Variable | Effect |
|---|---|
| `DLYT_DATA_DIR` | Data directory for `learning.json` and component caches (default `~/.dlyt`). |
| `DLYT_DOWNLOADS` | Default download directory (default `~/Downloads/- YT Downloads -`; used directly when set). |
| `DLYT_SAMPLECUT_KEY` | Optional free Samplecut API key (`sc_…`); when unset the Samplecut fallback is skipped. |
| `DLYT_YTDL_URL` | Base URL for the enabled-by-default `yt-dl` fallback (default `https://yt.gifted.co.ke`; set to a self-hosted `yt-dl` instance for regular use). |
| `DLYT_COOKIES` | Default cookie file path. |
| `DLYT_PROXY` | Default proxy URL. |
| `DLYT_DOWNLOAD_BUDGET_SECS` | Default per-track acquisition budget in seconds. |
| `DLYT_YTDLP` | Enable the optional external yt-dlp fallback (non-empty value other than `0/false/no/off`). |
| `DLYT_YTDLP_PATH` | Explicit path to the optional yt-dlp executable. |
| `DLYT_ALLOW_CATALOG` | `1/true/yes/on` allows the opt-in music-catalog substitute as a last resort. |
| `DLYT_CATALOG_ALLOW_REVIEW` | `1/true/yes/on` allows catalog matches that require review. |
| `DLYT_DISABLE_UPDATER` | If set, update checks report disabled and do not contact GitHub. |
| `DLYT_PACKAGE_MANAGED` | If set, update installation is refused for package-managed installs. |
| `DLYT_REPO_OWNER`, `DLYT_REPO_NAME` | GitHub release repository override (default `danielytuk/dlyt`). |
| `DLYT_DISABLE_COMPONENT_UPDATES` | `1/true/yes/on` disables automatic component-cache refreshes. |
| `DLYT_PLAYERS_URL` | Custom URL for player-profile override JSON. |
| `DLYT_TUBEHAUS_URL`, `DLYT_INVIDIOUS_URL`, `DLYT_SELFHOSTED_URL` | Configured Invidious-compatible endpoint fallback. |
| `DLYT_METING_URL`, `MUSIC_PARSER_URLS` | Comma/semicolon-separated catalog endpoint lists. |
| `MONOCHROME_SESSION`, `MONOCHROME_QUALITY` | Optional Monochrome catalog session (`lossless`, `high`, or `low`). |

Component auto-refresh is best-effort and bounded; failures keep the embedded/cached fallbacks and never block a download.

## Troubleshooting

- **"Playlist link detected" in scripts:** pass `--playlist` or `--single` explicitly.
- **A playlist track failed:** inspect `.dlyt-checkpoint.json`, fix the cause (for example cookies/proxy/network), then rerun with `--resume` or `--retry-failed`.
- **Shazam times out or errors:** it is nonfatal; secondary providers still run and diagnostics show the error. Use `--review` if the result needs correction.
- **Wrong metadata:** run with `--review`, choose/edit the right candidate, and confirm. Inspect learned state with `dlyt learning show`; reset with `dlyt learning reset`.
- **Linux build or GUI errors:** install the Slint/winit development packages listed under Build, or build without the GUI feature set.
- **Update refused:** package-manager/read-only installs and checksum mismatches fail safely without changing the current binary. Use the matching package manager or reinstall from the release assets.
- **Optional yt-dlp:** it is never required. Only use `--ytdlp` / `DLYT_YTDLP` when you have installed it and want it as a fallback.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo check --all-targets --no-default-features
cargo check --all-targets --no-default-features --features mp3,flac,youtube,shazam
cargo check --all-targets --no-default-features --features gui
```

Live network tests are ignored by default:

```sh
cargo test --test live -- --ignored --nocapture
```

CI runs formatting, Clippy with warnings denied, tests, and the feature matrix on push and pull requests. Releases are built from `vX.Y.Z` tags with verification of `SHA256SUMS`.

## Legal and licensing

DLYT is licensed under GPL-3.0-or-later. See `LICENSE` for the full license and `NOTICE` for attribution and third-party component notes. Provider metadata and artwork remain subject to their respective owners' terms and rights.
