# Changelog

All notable changes to DLYT are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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

[1.2.0]: https://github.com/danielytuk/dlyt/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/danielytuk/dlyt/compare/v1.0.0...v1.1.0
