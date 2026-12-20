use serde::{Serialize, Serializer};
use thiserror::Error;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("database error: {0}")]
    Database(String),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("keyring error: {0}")]
    Keyring(String),

    #[error("session expired or Cloudflare challenge required: {0}")]
    SessionOrCloudflareChallenge(String),

    #[error("sync error: {0}")]
    Sync(String),

    #[error("portal resolution failed: {0}")]
    PortalResolutionFailed(String),

    #[error("lecture {lecture_id} is DRM-protected and available for live playback only")]
    DrmProtectedLiveOnly { lecture_id: i64 },

    #[error("DRM black frame detected during screen capture")]
    DrmBlackFrameDetected,

    #[error("download error: {0}")]
    Download(String),

    #[error("required sidecar missing: {0}")]
    SidecarMissing(String),

    #[error("encryption error: {0}")]
    Encryption(String),

    #[error("OCR error: {0}")]
    Ocr(String),

    #[error("Obsidian sync error: {0}")]
    ObsidianSync(String),

    #[error("WASM plugin error: {0}")]
    WasmPlugin(String),

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("windowing error: {0}")]
    Windowing(String),

    #[error("operation cancelled")]
    Cancelled,
}

impl AppError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Database(_) => "DATABASE",
            Self::Io(_) => "IO",
            Self::Serialization(_) => "SERIALIZATION",
            Self::Keyring(_) => "KEYRING",
            Self::SessionOrCloudflareChallenge(_) => "SESSION_OR_CLOUDFLARE_CHALLENGE",
            Self::Sync(_) => "SYNC",
            Self::PortalResolutionFailed(_) => "PORTAL_RESOLUTION_FAILED",
            Self::DrmProtectedLiveOnly { .. } => "DRM_PROTECTED_LIVE_ONLY",
            Self::DrmBlackFrameDetected => "DRM_BLACK_FRAME_DETECTED",
            Self::Download(_) => "DOWNLOAD",
            Self::SidecarMissing(_) => "SIDECAR_MISSING",
            Self::Encryption(_) => "ENCRYPTION",
            Self::Ocr(_) => "OCR",
            Self::ObsidianSync(_) => "OBSIDIAN_SYNC",
            Self::WasmPlugin(_) => "WASM_PLUGIN",
            Self::Unauthorized(_) => "UNAUTHORIZED",
            Self::InvalidInput(_) => "INVALID_INPUT",
            Self::NotFound(_) => "NOT_FOUND",
            Self::Windowing(_) => "WINDOWING",
            Self::Cancelled => "CANCELLED",
        }
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Database(err.to_string())
    }
}

#[derive(Serialize)]
struct SerializedAppError {
    code: &'static str,
    message: String,
}

impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        SerializedAppError {
            code: self.code(),
            message: self.to_string(),
        }
        .serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_cloudflare_challenge_error() {
        let err = AppError::SessionOrCloudflareChallenge("cf_clearance expired".to_string());
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["code"], "SESSION_OR_CLOUDFLARE_CHALLENGE");
        assert!(json["message"]
            .as_str()
            .unwrap()
            .contains("cf_clearance expired"));
    }

    #[test]
    fn serializes_drm_protected_live_only_error() {
        let err = AppError::DrmProtectedLiveOnly { lecture_id: 42 };
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["code"], "DRM_PROTECTED_LIVE_ONLY");
        assert!(json["message"].as_str().unwrap().contains("42"));
    }

    #[test]
    fn serializes_drm_black_frame_and_cancelled_errors() {
        let drm = serde_json::to_value(AppError::DrmBlackFrameDetected).unwrap();
        assert_eq!(drm["code"], "DRM_BLACK_FRAME_DETECTED");
        assert!(!drm["message"].as_str().unwrap().is_empty());

        let cancelled = serde_json::to_value(AppError::Cancelled).unwrap();
        assert_eq!(cancelled["code"], "CANCELLED");
        assert_eq!(cancelled["message"], "operation cancelled");
    }

    #[test]
    fn serializes_unauthorized_and_io_errors() {
        let unauth = serde_json::to_value(AppError::Unauthorized("invalid token".into())).unwrap();
        assert_eq!(unauth["code"], "UNAUTHORIZED");
        assert!(unauth["message"]
            .as_str()
            .unwrap()
            .contains("invalid token"));

        let io_err = AppError::from(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing file",
        ));
        let json = serde_json::to_value(&io_err).unwrap();
        assert_eq!(json["code"], "IO");
        assert!(json["message"].as_str().unwrap().contains("missing file"));
    }
}
