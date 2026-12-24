# Changelog

All notable changes to DLYT are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.4.2] - 2026-12-24

### Fixed

- Linux build failure from the 1.4.0 GUI rewrite: a needless `return` in the Unix branch of the GUI's open-file helper failed the Linux lint step. Removed so release builds pass again. (1.4.1's release never published due to this; 1.4.2 supersedes it with no other changes.)

## [1.4.1] - 2026-12-24

### Fixed

- GUI playlist detection regression from 1.4.0: links that point to a video inside a playlist (watch/shorts URLs carrying a `list=` parameter) were silently queued as a single track and downloaded immediately, instead of offering the playlist choice. Such links now show an inline "Video or whole playlist?" panel in the GUI — "Download this video" strips the playlist parameters and downloads the current track, "Whole playlist" opens the track checklist, and "Cancel" drops the item. Playlist-only links continue to open the checklist directly.

## [1.4.0] - 2026-12-24

### Added

- Redesigned the GUI as a single two-column window with a download queue. Paste a link and it starts automatically; more links can be pasted and queued while downloads run (up to two at a time), each with its own progress, Cancel, Retry, and Open actions — no more waiting for one download to finish before adding the next.
- Playlist track selection and metadata review now happen inline in the window's right-hand panel (with plain-words states such as "Needs your check"), instead of separate popup windows. Review shows the common fields first, with recording details (ISRC, track/disc numbers, composer, label, lyrics, provenance) behind a collapsible section.
- Added a "Skip tracks already downloaded" option to the GUI.
- When a source title declares a remix or other version but no provider has that exact version, DLYT now derives a candidate from a confident match of the original song: the version suffix and remixer come from the source title, most descriptive metadata (artist, genre, composer, artwork) is inherited, and recording-specific identity from the original (ISRC, provider IDs, barcode-style fields, album/track/disc numbers) is cleared. Confident derived matches save directly; weaker ones open review with the derived candidate pre-selected.

### Changed

- The GUI is now one fixed-size 980×660 window (still non-resizable, no maximise button). The separate playlist and review windows are gone.
- Watch links that also carry a playlist parameter now queue the current track directly in the GUI instead of prompting; paste a playlist-only link to choose tracks.

### Fixed

- Closing the metadata review window no longer leaves the GUI stuck: previously the close button (X) never resolved the pending review, so the download hung and the window stayed locked. Review is inline now, and "Use recommended" (or closing) resolves it with the recommended candidate while other queued downloads continue.

## [1.3.0] - 2026-12-23

### Added

- Added an MP3/FLAC format selector, a Clear button for the URL field, and an "Open downloads folder" button to the GUI main window.
- Added a live selected-track count to the playlist selector, and double-click-to-accept on review candidates.
- Refreshed the GUI with a gradient equalizer header tile, animated working indicator and progress bar, hover/press animation on candidate rows, and focus glow on metadata fields, keeping the dark theme.

### Changed

- All GUI windows are now fixed-size: they can no longer be resized or maximised (the maximise button is disabled).
- Playlist and review windows keep their previous default sizes; the main window is slightly taller to fit the update banner and playlist prompt at its fixed size.

### Fixed

- Audio is no longer tampered with in conversion. Downloads are decoded once at their native sample rate and channel count (previously everything was forced to 44.1 kHz stereo, clamped to [-1, 1], zero-padded and re-encoded at 128 kbps). When the downloaded audio already matches the requested MP3/FLAC format it is copied byte-for-byte and only tags are rewritten; otherwise MP3 is encoded as float PCM at 320 kbps best-quality settings and FLAC losslessly at the native rate/channels/bit depth, with no level change.
- Remixes (and other identity versions such as live, acoustic or sped-up versions) explicitly declared in the source title are no longer silently matched and saved as the original recording. Such candidates now carry a blocking version conflict below the auto-fill threshold so they require review, provider searches keep the version in the query, the remixer is credited from the source title, and unreviewed outputs preserve the source version suffix (e.g. "(DJ X Remix)") instead of dropping it.

## [1.2.0] - 2026-12-22

### Added

- Added automatic update checking in the GUI. DLYT now checks GitHub releases on startup and, when a newer version exists, shows a non-intrusive banner in the main window with "Update now" and "Later" actions. Choosing "Update now" downloads the matching release binary, verifies its SHA-256 checksum against `SHA256SUMS`, replaces the app, and restarts it. The existing `dlyt update` CLI command remains available, and the check can be disabled with `DLYT_DISABLE_UPDATER`.

### Changed

- Redesigned the GUI metadata review window to be cleaner and more compact: candidates are now full-width rows with colour-coded confidence badges (grey for no match, amber for weak, blue for partial, green for confident, teal for verified), and metadata fields use slim aligned inputs that no longer overlap or overflow the window.
- Slightly compacted the playlist track selector window.

### Fixed

- Fixed the metadata review fields overflowing the window and overlapping each other at smaller window sizes.

## [1.1.0] - 2026-05-08

### Added

- Added a GUI playlist track selector so playlist downloads can be limited to chosen tracks before downloading.
- Added `yt-dl` as an enabled-by-default remote audio fallback. It uses the public
  `https://yt.gifted.co.ke` testing instance by default and accepts a self-hosted
  base URL through `DLYT_YTDL_URL`.
- Added live fallback audio regression coverage for the three reference tracks.
- Added unit coverage for the default public mirror ladder and `yt-dl` response
  parsing, including probe confirmation, URL fallback, format handling, and API
  error reporting.

### Changed

- Overhauled the GUI metadata review window with clearer layout, labeled fields, candidate confidence/tier details, and separated conflict/provenance panels.
- Changed the default download directory to `Downloads/- YT Downloads -`, with
  playlist tracks stored in `<base>/<Playlist>/`. Explicit `--output` and
  `DLYT_DOWNLOADS` paths are still used directly.
- Kept all working public acquisition mirrors enabled by default and ordered the
  fallback ladder by observed reliability: native InnerTube, optional `yt-dlp`,
  configured Invidious-compatible endpoint, `yt-dl`, TubeOffline/ivigo,
  Invidious, Piped, Samplecut (when keyed), GenDownload, and the opt-in
  music-catalog substitute.
- Bounded each Invidious/Piped instance attempt with its own timeout, reused the
  last working instance, and added health cooldowns so failing mirrors fall
  through without consuming the whole track budget.
- Made Samplecut available only when `DLYT_SAMPLECUT_KEY` is set, added Bearer
  authentication and the documented 210-second request timeout, rejected trimmed
  clips, read response title/duration metadata, and surfaced structured API error
  details.
- Classified authentication failures such as `401`, `api_key_required`,
  `invalid_api_key`, and `revoked_api_key` as login/credential errors.
- Ran Deezer top-result detail enrichment concurrently instead of sequentially.
- Updated the README configuration documentation, provider notice, and
  `dlyt doctor` source ladder to reflect the current behavior.

### Fixed

- Fixed GUI metadata review accepting the first candidate's hidden metadata when a different candidate was selected; confirmed edits now preserve the selected candidate's IDs/artwork/provenance.
- Fixed decoded audio corruption when container metadata disagreed with the
  decoder's actual sample rate or channel count, which could duplicate stereo
  channels and play converted audio at the wrong speed.
- Tightened audio duration validation to catch sample-rate mismatches and wrong-speed downloads that were just inside the old tolerance.
- Fixed resampler chunk and tail handling to use reusable input/output buffers
  and preserve the expected output length.
- Hardened audio validation to reject decode failures, truncated streams, and
  audio significantly longer than the expected duration, catching wrong-speed or
  mismatched files before tagging.
- Avoided a redundant full decode in the shared validation gate when a source
  already validated its own output, while retaining validation for every other
  source.
- Optimized streamed writes with buffered output and reused MP3 encoder buffers.

[1.4.2]: https://github.com/danielytuk/dlyt/compare/v1.4.1...v1.4.2
[1.4.1]: https://github.com/danielytuk/dlyt/compare/v1.4.0...v1.4.1
[1.4.0]: https://github.com/danielytuk/dlyt/compare/v1.3.0...v1.4.0
[1.3.0]: https://github.com/danielytuk/dlyt/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/danielytuk/dlyt/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/danielytuk/dlyt/compare/v1.0.0...v1.1.0
