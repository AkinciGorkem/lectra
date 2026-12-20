# Lectra

Lectra is a local-first, open-source desktop code-along learning workspace for Windows 11, compatible with Udemy. It combines a Rust and Tauri v2 backend, a Svelte 5 and Tailwind CSS v4 frontend, and a local SQLite WAL and FTS5 database.

![Lectra 3-pane code-along workspace with non-occluding dual subtitles and anchored notes](docs/assets/workspace-code-along.png)

## Multi-account library, offline queue, and study analytics

Lectra syncs Personal, Personal Plan, Business SSO, and Gale Library accounts into a virtualized local library grid, manages resumable offline downloads and encrypted course vaults, and logs second-accurate watch telemetry into a 365-day study heatmap with Markdown portfolio export.

![Lectra multi-account course library, offline download queue, and 365-day study heatmap](docs/assets/library-and-analytics.png)

## Architecture

### Dual-engine media, sidecars, and local hybrid search

Lectra separates live streaming playback from offline study through a dual-engine router in `src-tauri/src/player_bridge/mod.rs`.

![Lectra dual-engine architecture diagram](docs/assets/architecture-dual-engine.svg)

- **Engine A (Evergreen WebView2 child view).** Mounted inside `#player-stage-anchor` via Tauri v2 `Window::add_child("engine-a")` under `src-tauri/capabilities/udemy-child.json` with zero filesystem, shell, sidecar, store, or database permissions. Engine A plays DRM-protected lectures over lawful W3C EME (`https://`), enterprise SSO portals (Okta, Azure AD, Google), Personal Plan, Gale library portals, quizzes, and coding exercises. An injected script removes site navigation chrome, clears stuck control overlays on pointer exit, and tears down stale `<video>` and `<audio>` nodes during SPA navigation to prevent double audio.
- **Engine B (offline native asset player).** Plays locally archived non-DRM videos via Tauri `asset://` URLs with `0.75x` to `2.5x` speed presets, `A-B` segment looping, an `H.264` compatibility toggle, and focus-safe `Space` playback handling. Switching to Engine B destroys Engine A so no hidden WebView2 instance holds memory or intercepts input.

### Win32 HWND airspace and capability isolation

Native child WebView2 `HWND`s paint above HTML DOM layers on Windows. Lectra manages native bounds and trust boundaries across three separate Tauri v2 capability scopes.

![Lectra security boundary and Win32 HWND airspace model](docs/assets/security-airspace-model.svg)

- **Reference-counted overlay hiding.** `#player-stage-anchor` tracks viewport geometry via `ResizeObserver` and pushes `LogicalRect` updates to `resize_child_player`. `overlayStore` calls `set_child_player_visibility(false)` whenever the `Ctrl+K` command palette, Downloads drawer, account modal, settings modal, or a non-workspace view opens, then restores visibility and resyncs bounds once every overlay closes.
- **Non-occluding subtitle and control strips.** Dual subtitles (`DualSubtitleStrip`) and playback controls (`TransportBar`) render in dedicated flex rows below the video stage so bottom-line IDE code stays readable.
- **Mica backdrop and deferred tray startup.** `window-vibrancy::apply_mica` applies the Windows 11 Mica material with a `#292929` fallback. When `start_minimized_to_tray` is enabled, the main window initializes visible and defers `.hide()` until 100 ms after the frontend `lectra://webview-ready` handshake to avoid WebView2 `HRESULT 0x80070578`.
- **Click-through Mini PiP.** The `/pip/` route runs in a frameless, transparent, always-on-top window. A cancellable 50 ms Tokio task polls Win32 `GetCursorPos` and `GetWindowRect`, switching `set_ignore_cursor_events` and opacity (`1.0` vs `0.4`) only when the pointer crosses the DPI-scaled 36 px top control bar.

## Subsystem highlights

- **Cloudflare TLS bridge and portal resolution.** Account metadata and curriculum sync execute through an authenticated WebView2 `fetch` bridge (`src-tauri/capabilities/sync-bridge.json`) so API requests use Chromium and Edge TLS and `cf_clearance` state. Background file downloads use a separate `reqwest` client with the `Lectra/<version>` user agent. Portal subdomains (`www`, enterprise SSO tenant, or `gale`) resolve strictly from `access_token` and `dj_session_id` cookie domains while excluding `trk`, `analytics`, `events`, and `pixel`. Missing `results` payloads or challenge pages raise `AppError::SessionOrCloudflareChallenge`.
- **Downloader, Course Vault, and HEVC transcoding.** Resumable Tokio download queue with section range parsing (`1, 3-5`), token-bucket KB/s throttling, a configurable `01:00` to `06:00` night window scheduler, WinRT `NetworkInformation` metered-connection auto-pause, missing-files auditing, atomic archive directory relocation, optional 1 MiB chunked AES-256-GCM + Argon2id (`LECTRA_V1`) Course Vault encryption, and hardware-accelerated HEVC transcoding (`hevc_nvenc`, `hevc_qsv`, `hevc_amf`, or `libx265` fallback).
- **Subtitles, anchored notes, Obsidian sync, OCR, and Anki.** VTT and SRT parser ordering cues by `start_ms` with technical glossary repair, two-point linear waveform drift sync, transcript-anchored Markdown notes with trigram and Levenshtein fuzzy timestamp realignment across lecture edits, bidirectional Obsidian vault sync using `notify-debouncer-full` (350 ms) with SHA-256 self-write deduplication, offline code frame OCR via WinRT `Windows::Media::Ocr::OcrEngine` with pure-Rust `ocrs` fallback, and Anki `.tsv` and `.apkg` deck export.
- **Hybrid semantic search, Whisper ASR, and analytics.** Pure-Rust `Model2Vec` static embedding reader (`LM2V` binary format with subword projection fallback) storing L2 unit-normalized vectors in `subtitle_cues.embedding_blob` fused via Reciprocal Rank Fusion (`k = 60`) with SQLite `FTS5` (`unicode61 remove_diacritics 2`). Includes optional `whisper-cli` offline transcription, second-accurate study session logging, a titlebar Pomodoro timer, and CV/portfolio Markdown export.
- **WASM plugins and Discord presence.** Includes a sandboxed `extism` WebAssembly export host (`markdown-syllabus-v1` built-in plus custom `.wasm` modules) and opt-in Discord Rich Presence (disabled by default).

## Keyboard ergonomics

| Shortcut | Action | Scope |
|---|---|---|
| `Space` | Toggle play or pause | Workspace (ignored when focus is inside editors, inputs, or modals) |
| `B` | Save timestamped bookmark anchored to active transcript cue | Workspace |
| `H` | Save highlighted transcript excerpt as a Markdown note | Workspace |
| `Ctrl+K` | Toggle hybrid lexical and semantic search command palette | Global within app |
| `Ctrl+B` | Toggle curriculum sidebar | Workspace |
| Titlebar lock button | Suppress global hardware media shortcuts (SMTC Shortcut Lock) while coding | Global |

## Browser companion and MCP integration

Lectra runs an Axum HTTP server bound strictly to `127.0.0.1:47720`. Every endpoint checks the 64-character hex `X-Lectra-Pairing-Token` header in constant time via `subtle::ConstantTimeEq` and returns `401 Unauthorized` on missing or invalid tokens (`OPTIONS` CORS preflight is permitted).

### Manifest V3 browser extension pairing

1. Open **Settings** in the left activity rail and generate a local pairing token.
2. Open `chrome://extensions` or `edge://extensions`, enable **Developer mode**, and load `browser-extension/` (or the unzipped `lectra-browser-extension-mv3.zip` release asset).
3. Open the Lectra Companion popup, paste the pairing token, and select **Save & Test** (`GET /api/v1/health`).
4. Open any course or lecture page on `*.udemy.com` and select **Open in Lectra** (`POST /api/v1/handoff`).

### Local MCP server

External AI tools can query your local SQLite library over JSON-RPC 2.0 at `POST http://127.0.0.1:47720/mcp` with header `X-Lectra-Pairing-Token: <token>`. Exposed tools:

- `lectra_search_library`: hybrid `FTS5` and `Model2Vec` search across courses, lectures, notes, and subtitle cues.
- `lectra_list_courses`: filtered course catalog metadata and progress ratios.
- `lectra_get_lecture_notes`: timestamped notes, highlights, and code OCR entries for a lecture.
- `lectra_get_study_summary`: annual watch time, Pomodoro counts, and streak metrics.

## Lawful DRM boundary

Lectra contains zero decryption keys, CDM extraction logic, or DRM circumvention code. During sync, `src-tauri/src/api/drm.rs` inspects `course_is_drmed`, `is_drmed`, `media_license_token`, and Widevine or PlayReady source manifests:

1. Flagged courses and lectures are recorded with `is_drm_flagged = 1` or `is_drm_protected = 1` in SQLite, and `stream_url_cache` is cleared.
2. `enqueue_download`, `transcode_lecture_hevc`, and `run_offline_whisper` reject flagged lectures with `AppError::DrmProtectedLiveOnly`.
3. `capture_frame_code_ocr` rejects DRM lectures and near-black protected frame captures with `AppError::DrmBlackFrameDetected`.
4. Playback of DRM lectures routes strictly to Engine A over `https://` using Windows Evergreen WebView2 W3C EME.

Lectra is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Udemy, Inc.

## Prerequisites

- Windows 11 (x64) with Microsoft Edge Evergreen WebView2 Runtime
- Visual Studio Build Tools (MSVC x64 C++ toolset and Windows 11 SDK)
- Rust stable toolchain (`rustc`, `cargo`, `rustfmt`, `clippy`)
- Node.js 22+ and `pnpm`
- PowerShell 7 (`pwsh`)

## Build, verify, and package

### 1. Install frontend dependencies

```pwsh
pnpm install
```

### 2. Provision SHA-256 verified sidecars

`yt-dlp` and `ffmpeg` binaries are untracked in Git and verified against upstream SHA-256 checksums before placement in `src-tauri/binaries/`:

```pwsh
pwsh -NoProfile -File scripts/ensure-sidecars.ps1
```

Pass `-IncludeWhisper` to also provision optional `whisper-cli`.

### 3. Run in development mode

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

The installer (`Lectra_<version>_x64-setup.exe`) writes to `src-tauri/target/release/bundle/nsis/` with `installMode: "currentUser"` and `AppUserModelID` set to `dev.lectra.app`.

## Security and contributing

- Report vulnerabilities privately through GitHub Security Advisories as described in [SECURITY.md](SECURITY.md).
- Read setup instructions, coding standards, and verification gates in [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT License. Copyright (c) 2026 AkinciGorkem. See [LICENSE](LICENSE).
