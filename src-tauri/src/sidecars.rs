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
    let exe_path = std::env::current_exe().ok();
    let dev_binaries = Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries");

    resolve_sidecar_path_in(
        kind,
        exe_path.as_deref().and_then(Path::parent),
        resource_dir,
        &dev_binaries,
        cfg!(debug_assertions),
    )
}

fn existing_file(path: PathBuf) -> Option<PathBuf> {
    path.is_file().then_some(path)
}

fn resolve_sidecar_path_in(
    kind: SidecarKind,
    exe_dir: Option<&Path>,
    resource_dir: Option<&Path>,
    dev_binaries: &Path,
    debug_build: bool,
) -> AppResult<PathBuf> {
    let bundled = kind.bundled_filename();
    if kind == SidecarKind::WhisperCli {
        if let Some(path) = resource_dir
            .into_iter()
            .chain(debug_build.then_some(dev_binaries))
            .find_map(|dir| existing_file(dir.join("whisper").join(&bundled)))
        {
            return Ok(path);
        }
    }

    let triple = kind.target_triple_filename();
    let find_in_dir =
        |dir: &Path| existing_file(dir.join(&bundled)).or_else(|| existing_file(dir.join(&triple)));

    exe_dir
        .into_iter()
        .chain(resource_dir)
        .find_map(find_in_dir)
        .or_else(|| resource_dir.and_then(|dir| find_in_dir(&dir.join("binaries"))))
        .or_else(|| existing_file(dev_binaries.join(&triple)))
        .ok_or_else(|| {
            let message = if kind == SidecarKind::WhisperCli {
                format!(
                    "{bundled} not found. Run scripts/ensure-sidecars.ps1 with -IncludeWhisper \
                     or install a Whisper-enabled package"
                )
            } else {
                format!("{} ({triple})", kind.binary_base_name())
            };
            AppError::SidecarMissing(message)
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
    fn missing_whisper_cli_explains_how_to_install_it() {
        let nonexistent = std::env::temp_dir().join(format!("lectra-missing-{}", Uuid::new_v4()));

        let err = resolve_sidecar_path_in(SidecarKind::WhisperCli, None, None, &nonexistent, true)
            .unwrap_err();
        assert!(matches!(
            &err,
            AppError::SidecarMissing(message)
                if message.contains("-IncludeWhisper") && message.contains("Whisper-enabled package")
        ));
        assert_eq!(err.code(), "SIDECAR_MISSING");
    }

    #[test]
    fn whisper_prefers_packaged_then_debug_runtime_over_legacy_binary() {
        let dir = temp_test_dir("whisper-runtime");
        let resources = dir.join("resources");
        let binaries = dir.join("binaries");
        fs::create_dir_all(resources.join("whisper")).unwrap();
        fs::create_dir_all(binaries.join("whisper")).unwrap();

        let kind = SidecarKind::WhisperCli;
        let bundled = kind.bundled_filename();
        let packaged_cli = resources.join("whisper").join(&bundled);
        let debug_cli = binaries.join("whisper").join(&bundled);
        let legacy_cli = dir.join(&bundled);
        let dev_triple_cli = binaries.join(kind.target_triple_filename());
        for path in [&packaged_cli, &debug_cli, &legacy_cli, &dev_triple_cli] {
            fs::write(path, b"stub").unwrap();
        }

        let resolve = |debug| {
            resolve_sidecar_path_in(kind, Some(&dir), Some(&resources), &binaries, debug).unwrap()
        };
        assert_eq!(resolve(false), packaged_cli);
        assert_eq!(resolve(true), packaged_cli);
        fs::remove_file(packaged_cli).unwrap();

        assert_eq!(resolve(true), debug_cli);
        assert_eq!(resolve(false), legacy_cli);
        fs::remove_file(debug_cli).unwrap();

        assert_eq!(resolve(true), legacy_cli);
        fs::remove_file(legacy_cli).unwrap();

        assert_eq!(resolve(true), dev_triple_cli);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ordinary_sidecars_use_the_existing_resource_layout() {
        let dir = temp_test_dir("res-dir");
        let runtime_dir = dir.join("whisper");
        fs::create_dir(&runtime_dir).unwrap();

        let kind = SidecarKind::Ffmpeg;
        let bundled = kind.bundled_filename();
        let expected_path = dir.join(&bundled);
        fs::write(runtime_dir.join(bundled), b"stub").unwrap();
        fs::write(&expected_path, b"stub").unwrap();

        let resolved =
            resolve_sidecar_path_in(kind, None, Some(&dir), &dir.join("binaries"), true).unwrap();
        assert_eq!(resolved, expected_path);

        let _ = fs::remove_dir_all(&dir);
    }
}
