# Changelog

All notable changes to Lectra are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-19

### Added

- Local-first Windows learning workspace compatible with Udemy, with multi-account sign-in, course synchronization, and a virtualized library.
- Live WebView2 playback and offline playback with A/B looping, speed controls, system media controls, and click-through Mini PiP.
- Resumable offline downloads with bandwidth limits, scheduled downloads, metered-network protection, archive relocation, encrypted vaults, and HEVC transcoding for eligible media.
- Dual subtitles, waveform synchronization, transcript-anchored notes, Obsidian synchronization, code OCR, and Anki export.
- Hybrid library search, optional offline Whisper transcription, study heatmaps, Pomodoro tracking, and portfolio export.
- Local authenticated REST and MCP endpoints, a Manifest V3 browser companion, clipboard handoff, WASM exports, and Discord presence.
- Per-user NSIS installer configuration, updater support, SHA-256-verified sidecar provisioning, and Windows CI and release workflows.

### Changed

- Kept subtitles and transport controls below the video stage and pre-normalized search embeddings for faster queries.
- Added architecture documentation, build instructions, DRM boundaries, and repository contribution and security guidance.

### Fixed

- Deferred tray hiding until WebView2 is ready and tightened session-cookie portal resolution.
- Prevented overlapping playback audio and guarded keyboard shortcuts while editing notes or searching.
- Restored keyboard focus and child-player visibility after closing the command palette.
- Prevented a reactive course-reload loop on startup.
