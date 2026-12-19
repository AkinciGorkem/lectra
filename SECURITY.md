# Security policy

## Supported versions

| Version | Supported |
| ------- | --------- |
| 0.1.x   | Yes       |

## Reporting a vulnerability

Do not open public GitHub issues for security vulnerabilities.

Report vulnerabilities privately through GitHub Security Advisories:
https://github.com/AkinciGorkem/lectra/security/advisories/new

Include the following details in your report:

- Affected Lectra version, Windows 11 build, and WebView2 Runtime version.
- Affected subsystem or file path (for example, Tauri capabilities, loopback server, vault encryption, or sidecar provisioning).
- Step-by-step reproduction instructions or a minimal proof of concept.
- Assessment of potential impact.

Maintainers aim to acknowledge private reports within 72 hours and coordinate remediation before public disclosure.

## Security model

Lectra is a local-first Windows desktop application. Its security architecture relies on five boundaries:

### Tauri v2 capability isolation

Permissions are partitioned across three capability files under `src-tauri/capabilities/`:

- `main-ui.json`: Scoped to local `main` and `pip` windows with explicit `core:window`, `core:event`, `store`, `global-shortcut`, and `updater` permissions. Only this tier invokes the 46 typed Rust IPC commands registered in `src-tauri/src/lib.rs`.
- `sync-bridge.json`: Scoped to hidden `sync-bridge-*` windows (`local: false`, `remote: ["https://*.udemy.com/*"]`, `permissions: []`). Executes authenticated `fetch()` requests inside the WebView2 TLS stack and destroys the webview after returning JSON via `complete_webview_fetch`.
- `udemy-child.json`: Scoped to the Engine A child webview (`local: false`, `remote: ["https://*.udemy.com/*"]`, `webviews: ["engine-a"]`, `permissions: []`). It has zero filesystem, shell, sidecar, store, or SQLite access.

### Credential storage and Course Vault encryption

- Session cookies (`access_token`, `dj_session_id`, `client_id`) and the local pairing token are stored in Windows Credential Manager via the `keyring` crate under service `dev.lectra.app`. Secrets are never persisted in plaintext SQLite (`lectra.db`).
- Optional offline archive encryption (`src-tauri/src/downloader/vault.rs`) derives a 256-bit key with Argon2id and encrypts files in 1 MiB chunks using AES-256-GCM. Each `.lectra` file writes a `LECTRA_V1` header with random salt and base nonce, and binds magic bytes and chunk index into per-chunk associated data (AAD).

### Loopback HTTP and MCP boundary

- The local Axum server (`src-tauri/src/ecosystem/server.rs`) binds strictly to IPv4 loopback `127.0.0.1:47720`.
- Requests to `GET /api/v1/health`, `POST /api/v1/handoff`, and `POST /mcp` require a 64-character hex `X-Lectra-Pairing-Token` header verified with `subtle::ConstantTimeEq`. Missing or invalid tokens return `401 Unauthorized`. `OPTIONS` CORS preflight requests are permitted for the paired browser extension.
- Handoff URLs are restricted to valid `udemy.com` hosts and reject telemetry subdomains (`trk`, `analytics`, `events`, `pixel`).

### Sidecar integrity verification

- External binaries (`yt-dlp`, `ffmpeg`, and optional `whisper-cli`) are provisioned by `scripts/ensure-sidecars.ps1`.
- Every downloaded archive and extracted executable is verified against upstream SHA-256 checksums and pinned in adjacent `.sha256` files before execution.

### Lawful W3C EME DRM boundary

- Lectra inspects curriculum stream metadata in `src-tauri/src/api/drm.rs` (`course_is_drmed`, `media_license_token`, Widevine, PlayReady, and FairPlay indicators).
- DRM-protected lectures play exclusively inside Engine A over standard HTTPS using WebView2's built-in W3C EME implementation.
- Offline download workers reject DRM-protected lectures with `DRM_PROTECTED_LIVE_ONLY`.
- Frame OCR capture detects hardware-protected black frames and aborts with `DRM_BLACK_FRAME_DETECTED`.
- Pull requests or bug reports that attempt DRM circumvention, license extraction, or stream decryption bypass are out of scope and will be rejected.
