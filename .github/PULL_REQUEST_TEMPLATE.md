## Summary

Describe the change and the problem it solves. Link any related issue (`Fixes #123`).

## Testing notes

Describe how you verified this change on Windows 11 (Engine A live playback, Engine B offline archive, overlays, or automated tests).

## Verification checklist

- [ ] `cargo fmt --manifest-path src-tauri/Cargo.toml --check` passes
- [ ] `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` passes
- [ ] `cargo test --manifest-path src-tauri/Cargo.toml` passes
- [ ] `pnpm check` and `pnpm build` pass
- [ ] Win32 HWND airspace check verified (`overlayStore` hides and restores `engine-a` when adding modals, drawers, or routes)
- [ ] Zero `.unwrap()` or `.expect()` calls added in non-test Rust code
- [ ] Capability isolation (`src-tauri/capabilities/*.json`) and lawful W3C EME DRM boundary preserved
