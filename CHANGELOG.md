# Changelog

All notable changes to DLYT are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Added `yt-dl` as an enabled-by-default remote audio fallback. It uses the public
  `https://yt.gifted.co.ke` testing instance by default and accepts a self-hosted
  base URL through `DLYT_YTDL_URL`.
- Added live fallback audio regression coverage for the three reference tracks.
- Added unit coverage for the default public mirror ladder and `yt-dl` response
  parsing, including probe confirmation, URL fallback, format handling, and API
  error reporting.

### Changed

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

- Fixed decoded audio corruption when container metadata disagreed with the
  decoder's actual sample rate or channel count, which could duplicate stereo
  channels and play converted audio at the wrong speed.
- Fixed resampler chunk and tail handling to use reusable input/output buffers
  and preserve the expected output length.
- Hardened audio validation to reject decode failures, truncated streams, and
  audio significantly longer than the expected duration, catching wrong-speed or
  mismatched files before tagging.
- Avoided a redundant full decode in the shared validation gate when a source
  already validated its own output, while retaining validation for every other
  source.
- Optimized streamed writes with buffered output and reused MP3 encoder buffers.

[Unreleased]: https://github.com/danielytuk/dlyt/compare/v1.0.0...HEAD
