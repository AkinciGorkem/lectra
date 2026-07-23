use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidecarKind {
    YtDlp,
    Ffmpeg,
    WhisperCli,
}

impl SidecarKind {
    pub const fn binary_base_name(&self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp",
            Self::Ffmpeg => "ffmpeg",
            Self::WhisperCli => "whisper-cli",
        }
    }

    pub fn target_triple_filename(&self) -> String {
        format!(
            "{}-{}{}",
            self.binary_base_name(),
            current_target_triple(),
            std::env::consts::EXE_SUFFIX
        )
    }

    fn bundled_filename(&self) -> String {
        format!(
            "{}{}",
            self.binary_base_name(),
            std::env::consts::EXE_SUFFIX
        )
    }
}

const fn current_target_triple() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "aarch64-pc-windows-msvc"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-gnu"
    }
}

pub fn resolve_sidecar_path(kind: SidecarKind, resource_dir: Option<&Path>) -> AppResult<PathBuf> {
    let bundled = kind.bundled_filename();
    let triple = kind.target_triple_filename();

    let mut candidates = Vec::new();

    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            candidates.push(exe_dir.join(&bundled));
            candidates.push(exe_dir.join(&triple));
        }
    }

    if let Some(res_dir) = resource_dir {
        candidates.push(res_dir.join(&bundled));
        candidates.push(res_dir.join(&triple));
        candidates.push(res_dir.join("binaries").join(&bundled));
        candidates.push(res_dir.join("binaries").join(&triple));
    }

    let dev_binaries = Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries");
    candidates.push(dev_binaries.join(&triple));

    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            AppError::SidecarMissing(format!(
                "{} ({})",
                kind.binary_base_name(),
                kind.target_triple_filename()
            ))
        })
}

pub fn compute_file_sha256(path: &Path) -> AppResult<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];

    loop {
        let bytes_read = file.read(&mut buf)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buf[..bytes_read]);
    }

    Ok(hex::encode(hasher.finalize()))
}

pub fn verify_sidecar_sha256(path: &Path, expected_hex: &str) -> AppResult<bool> {
    let actual = compute_file_sha256(path)?;
    Ok(actual.eq_ignore_ascii_case(expected_hex.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    fn temp_test_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lectra-{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sidecar_filenames_match_expected_conventions() {
        assert_eq!(SidecarKind::YtDlp.binary_base_name(), "yt-dlp");
        assert_eq!(SidecarKind::Ffmpeg.binary_base_name(), "ffmpeg");
        assert_eq!(SidecarKind::WhisperCli.binary_base_name(), "whisper-cli");

        let triple_name = SidecarKind::YtDlp.target_triple_filename();
        assert!(triple_name.starts_with("yt-dlp-"));
        assert!(triple_name.ends_with(std::env::consts::EXE_SUFFIX));
    }

    #[test]
    fn compute_file_sha256_matches_known_vector() {
        let dir = temp_test_dir("sha256-vec");
        let file_path = dir.join("sample.bin");
        fs::write(&file_path, b"abc").unwrap();

        let digest = compute_file_sha256(&file_path).unwrap();
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_sidecar_sha256_handles_match_case_and_mismatch() {
        let dir = temp_test_dir("sha256-verify");
        let file_path = dir.join("payload.bin");
        fs::write(&file_path, b"lectra-sidecar-check").unwrap();

        let expected = compute_file_sha256(&file_path).unwrap();
        assert!(verify_sidecar_sha256(&file_path, &expected).unwrap());
        assert!(verify_sidecar_sha256(&file_path, &expected.to_uppercase()).unwrap());
        assert!(!verify_sidecar_sha256(
            &file_path,
            "0000000000000000000000000000000000000000000000000000000000000000"
        )
        .unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_sidecar_path_returns_sidecar_missing_for_nonexistent_resource_dir() {
        let nonexistent = std::env::temp_dir().join(format!("lectra-missing-{}", Uuid::new_v4()));

        let err = resolve_sidecar_path(SidecarKind::WhisperCli, Some(&nonexistent)).unwrap_err();
        assert!(matches!(err, AppError::SidecarMissing(_)));
        assert_eq!(err.code(), "SIDECAR_MISSING");
    }

    #[test]
    fn resolve_sidecar_path_finds_binary_in_custom_resource_dir() {
        let dir = temp_test_dir("res-dir");
        let expected_path = dir.join(SidecarKind::WhisperCli.bundled_filename());
        fs::write(&expected_path, b"stub").unwrap();

        let resolved = resolve_sidecar_path(SidecarKind::WhisperCli, Some(&dir)).unwrap();
        assert_eq!(resolved, expected_path);

        let _ = fs::remove_dir_all(&dir);
    }
}
