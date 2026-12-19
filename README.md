# Lectra

Lectra is a local-first, open-source desktop code-along learning workspace compatible with Udemy. It runs on Windows 11 with a Rust and Tauri v2 core, a Svelte 5 and Tailwind CSS v4 interface, and a local SQLite WAL and FTS5 store.

## Architecture overview

Lectra separates live streaming playback from offline study through a dual-engine design.

```text
+-----------------------------------------------------------------------+
| Main window (Tauri v2, Mica backdrop, 36px Snap-compatible titlebar)  |
| +------+----------------+-------------------------+-----------------+ |
| | Rail | Curriculum     | Video stage             | Workspace pane  | |
| | 48px | Ctrl+B tree    |  - Engine A: child HWND |  - Notes (B/H)  | |
| |      | Section prune  |    (WebView2 EME/SSO)   |  - Code OCR     | |
| |      | Missing badge  |  - Engine B: asset://   |  - Transcript   | |
| |      |                |    (local MP4/MKV)      |  - Attachments  | |
| |      |                +-------------------------+                 | |
| |      |                | Dual subtitle strip     |                 | |
| |      |                +-------------------------+                 | |
| |      |                | Transport control bar   |                 | |
| +------+----------------+-------------------------+-----------------+ |
+-----------------------------------------------------------------------+
```

### Dual-engine playback

- **Engine A (Evergreen WebView2 child view).** Mounted inside `#player-stage-anchor` via Tauri v2 `Window::add_child` under an isolated capability (`src-tauri/capabilities/udemy-child.json`) with zero filesystem, shell, sidecar, store, or database permissions. Engine A handles DRM-protected lectures over lawful W3C EME (`https://`), enterprise SSO portals (Okta, Azure AD, Google), Personal Plan, Gale library portals, quizzes, and coding exercises. An injected initialization script strips site navigation and sidebar clutter, clears stuck control gradients on pointer exit, and tears down stale `<video>` and `<audio>` elements during SPA transitions to stop double audio.
- **Engine B (offline native asset player).** Plays locally archived non-DRM videos via Tauri `asset://` URLs with `0.75x` to `2.5x` speed presets, `A-B` segment looping, an `H.264` compatibility toggle, and focus-safe `Space` playback handling. Switching to Engine B unloads and hides Engine A so no hidden WebView2 instance holds memory or overlaps the window.

### Win32 HWND airspace and code visibility

Native child WebView2 `HWND`s render above HTML DOM layers on Windows. Lectra tracks `#player-stage-anchor` with a `ResizeObserver` and pushes `LogicalRect` updates to `resize_child_player`. A reference-counted overlay manager (`overlayStore`) calls `set_child_player_visibility(false)` whenever the `Ctrl+K` command palette, Downloads drawer, account modal, settings modal, or a non-workspace view opens, then restores visibility and bounds once all overlays close.

Subtitles and transport controls never sit on top of the video canvas. Both render in dedicated horizontal flex strips below the video stage so bottom-line IDE code in lectures remains visible.

### Windows 11 desktop integration

- **Mica and startup tray guard.** `window-vibrancy::apply_mica` applies the Windows 11 Mica backdrop with a solid `#292929` CSS fallback. When `start_minimized_to_tray` is enabled, the main window initializes visible and defers `.hide()` until 100 ms after the frontend `lectra://webview-ready` handshake to avoid WebView2 `HRESULT 0x80070578` (`ERROR_INVALID_WINDOW_HANDLE`) startup failures.
- **SMTC and Shortcut Lock.** WinRT `SystemMediaTransportControls` exposes playback state and hardware media keys. Enabling Shortcut Lock suppresses global media hotkeys while coding.
- **Click-through Mini PiP.** The `/pip/` route runs in a frameless, transparent, always-on-top window. A cancellable 50 ms Tokio loop polls Win32 `GetCursorPos` and `GetWindowRect`, switching `set_ignore_cursor_events` and opacity (`1.0` vs `0.4`) only when the pointer crosses the DPI-scaled 36 px top control bar boundary.

### Cloudflare TLS separation and portal resolution

Primary JSON metadata and curriculum sync calls execute through an authenticated WebView2 `fetch` bridge (`sync-bridge.json` remote capability) so requests use the real Chromium and Edge TLS and HTTP/2 stack. Background file downloads use a separate `reqwest` client with the `Lectra/0.1.0` user agent rather than forged desktop Chrome or blacklisted mobile headers.

Portal subdomains (`www`, enterprise SSO tenant, or `gale`) are resolved strictly from the `domain` attribute of `access_token` and `dj_session_id` cookies while excluding `trk.udemy.com` and analytics hosts. Responses missing a `results` array or returning Cloudflare challenge pages raise `AppError::SessionOrCloudflareChallenge` instead of silently showing zero courses.

### Lawful DRM boundary

Lectra contains zero decryption keys, CDM extraction code, or DRM circumvention logic. During account sync, `api::drm` inspects `course_is_drmed`, `is_drmed`, `media_license_token`, and Widevine or PlayReady source flags:

1. Flagged courses and lectures are marked `is_drm_flagged = 1` or `is_drm_protected = 1` in SQLite, and `stream_url_cache` is cleared.
2. `enqueue_download`, `transcode_lecture_hevc`, and `run_offline_whisper` reject flagged lectures with `AppError::DrmProtectedLiveOnly`.
3. `capture_frame_code_ocr` rejects DRM lectures and near-black protected frame captures with `AppError::DrmBlackFrameDetected`.
4. Playback of DRM lectures routes exclusively to Engine A over `https://` using Windows Evergreen WebView2 W3C EME.

### Offline archiving, notes, search, and ecosystem

- **Downloader, storage, vault, and HEVC.** Resumable Tokio download queue with section range parsing (`1, 3-5`), token-bucket KB/s throttling, a configurable `01:00` to `06:00` night window scheduler, WinRT `NetworkInformation` metered-connection auto-pause, missing-files auditing, atomic archive directory relocation, chunked AES-256-GCM + Argon2id (`LECTRA_V1`) course vault encryption, and hardware-accelerated HEVC transcoding (`hevc_nvenc`, `hevc_qsv`, `hevc_amf`, or `libx265` fallback).
- **Subtitles, notes, Obsidian, OCR, and Anki.** VTT and SRT parser sorting cues by `start_ms` with technical glossary normalization, two-point linear waveform drift sync, transcript-anchored Markdown notes with trigram and Levenshtein fuzzy timestamp realignment across video edits, bidirectional Obsidian vault sync using `notify-debouncer-full` with SHA-256 self-write deduplication, offline code OCR via WinRT `Windows::Media::Ocr::OcrEngine` with pure-Rust `ocrs` fallback, and Anki `.tsv` and `.apkg` deck export.
- **Hybrid semantic search and analytics.** Pure-Rust `Model2Vec` static embedding reader (`LM2V` binary format with zero-dependency subword projection fallback) storing L2 unit-normalized vectors in `subtitle_cues.embedding_blob` for zero-allocation dot-product scoring fused via Reciprocal Rank Fusion with SQLite `FTS5` (`unicode61 remove_diacritics 2`). Includes optional `whisper-cli` offline transcription, a second-accurate study heatmap, a titlebar Pomodoro timer, and CV/portfolio Markdown export.
- **Companion server, MCP, extension, WASM, and Discord.** An Axum HTTP server bound strictly to `127.0.0.1:47720` enforces constant-time `X-Lectra-Pairing-Token` authentication (`401 Unauthorized` on missing or invalid tokens, permitting `OPTIONS` CORS preflight). It exposes `/api/v1/health`, `/api/v1/handoff` for the Manifest V3 companion in `browser-extension/`, and `POST /mcp` JSON-RPC 2.0 tools (`lectra_search_library`, `lectra_list_courses`, `lectra_get_lecture_notes`, `lectra_get_study_summary`). Also includes a clipboard Udemy URL detector, a sandboxed `extism` WASM export host (`markdown-syllabus-v1` built-in plus user `.wasm` modules), and opt-in Discord Rich Presence (disabled by default).

## Prerequisites

- Windows 11 (x64) with Microsoft Edge WebView2 Runtime
- Rust stable toolchain (`rustc`, `cargo`, `rustfmt`, `clippy`) with MSVC Build Tools and Windows 11 SDK
- Node.js 22+ and `pnpm`
- PowerShell 7 (`pwsh`)

## Build and verification

### 1. Install frontend dependencies

```pwsh
pnpm install
```

### 2. Provision SHA-256 verified sidecars

Sidecar binaries (`yt-dlp` and `ffmpeg`) are untracked in git and verified against upstream SHA-256 checksums before placement in `src-tauri/binaries/`:

```pwsh
pwsh -NoProfile -File scripts/ensure-sidecars.ps1
```

Pass `-IncludeWhisper` to also provision optional `whisper-cli`.

### 3. Run development mode

```pwsh
pnpm tauri dev
```

### 4. Run full verification gates

```pwsh
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
pnpm check
pnpm build
```

### 5. Build the per-user NSIS installer

```pwsh
pnpm tauri build --bundles nsis
```

The generated installer (`Lectra_0.1.0_x64-setup.exe`) is written to `src-tauri/target/release/bundle/nsis/` with `installMode: "currentUser"` and `AppUserModelID` set to `dev.lectra.app`.

## Browser companion setup

1. Open **Settings** in Lectra's left activity rail and generate a local pairing token.
2. Load `browser-extension/` as an unpacked Manifest V3 extension in Chromium or Edge (`chrome://extensions` with Developer Mode enabled).
3. Open the Lectra Companion popup, paste the token into the Pairing Token field, and click **Save & Test**.
4. Open any Udemy course or lecture tab and click **Open in Lectra**.

## License

MIT License. Copyright (c) 2026 AkinciGorkem. See [LICENSE](LICENSE).
