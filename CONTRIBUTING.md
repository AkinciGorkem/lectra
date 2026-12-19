# Contributing to Lectra

Thank you for contributing to Lectra. This guide covers local setup on Windows 11, required verification checks, and project coding standards.

## Prerequisites (Windows 11 x64)

Install the following toolchain components before building Lectra:

- Visual Studio Build Tools with the Desktop development with C++ workload (MSVC toolset and Windows 11 SDK).
- Rust stable toolchain (`rustup`, `cargo`, `rustfmt`, `clippy`).
- Node.js 22 or newer.
- `pnpm` (Corepack or standalone install).
- PowerShell 7 (`pwsh`).
- Microsoft Edge WebView2 Evergreen Runtime.

## Local setup

1. Install frontend dependencies:

   ```pwsh
   pnpm install
   ```

2. Provision SHA-256 verified sidecar binaries (`yt-dlp` and `ffmpeg`):

   ```pwsh
   pwsh -NoProfile -File scripts/ensure-sidecars.ps1
   ```

   To include the optional local `whisper-cli` binary for offline transcription, pass `-IncludeWhisper`:

   ```pwsh
   pwsh -NoProfile -File scripts/ensure-sidecars.ps1 -IncludeWhisper
   ```

3. Start the desktop app in development mode:

   ```pwsh
   pnpm tauri dev
   ```

## Mandatory verification gates

Run all five checks locally and ensure they pass with zero warnings before opening a pull request:

```pwsh
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
pnpm check
pnpm build
```

## Coding standards

### Rust backend (`src-tauri/`)

- Return `AppResult<T>` from fallible operations and map domain failures into typed `AppError` variants in `src-tauri/src/error.rs`.
- Do not add `.unwrap()` or `.expect()` calls outside `#[cfg(test)]` modules.
- Thread a `CancellationToken` into every long-lived background loop or task so shutdown cancels cleanly without orphaned workers.
- Emit structured diagnostics with `tracing` (`tracing::info!`, `tracing::warn!`, `tracing::error!`) instead of `println!` or `eprintln!`. Never log session cookies, pairing tokens, or vault passphrases.
- Preserve Tauri capability boundaries in `src-tauri/capabilities/` (`main-ui.json`, `sync-bridge.json`, `udemy-child.json`). Never grant filesystem, shell, sidecar, store, or SQLite permissions to remote webviews.

### Svelte 5 frontend (`src/`)

- Use Svelte 5 runes (`$state`, `$derived`, `$effect`) for component and store reactivity.
- Keep strict TypeScript types everywhere. Do not introduce `any`.
- Route all backend calls through typed wrappers in `src/lib/ipc/index.ts`.

### Win32 HWND airspace rules

Engine A mounts a native Win32 child WebView2 `HWND` (`engine-a`) synced to `#player-stage-anchor`. On Windows, a native child `HWND` always renders above HTML DOM elements regardless of CSS `z-index`.

- Any modal, drawer, command palette, or non-player route that overlaps the video stage must acquire an overlay lock through `overlayStore` so `set_child_player_visibility(false)` hides the `HWND` while overlays are open and restores it with a `requestAnimationFrame` bounds resync when all overlays close.
- Keep persistent chrome such as `DualSubtitleStrip` outside `#player-stage-anchor`.

### Lawful W3C EME DRM boundary

- Lectra never circumvents W3C EME DRM, extracts keys, or downloads DRM-protected streams.
- All changes to `src-tauri/src/api/drm.rs`, `src-tauri/src/downloader/`, `src-tauri/src/ocr/`, and `src-tauri/src/player_bridge/` must preserve `DRM_PROTECTED_LIVE_ONLY` and `DRM_BLACK_FRAME_DETECTED` enforcement.

### Commit messages

Use Conventional Commits for commit messages and pull request titles:

- `feat(player): ...`
- `fix(airspace): ...`
- `docs(security): ...`
- `ci(release): ...`
- `refactor(db): ...`
