use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use chrono::{DateTime, Local, Timelike};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::auth::{CredentialStore, InMemoryCredentialStore, WindowsKeyringStore};
use crate::db::Database;
use crate::downloader::DownloaderRuntime;
use crate::ecosystem::discord::DiscordPresenceManager;
use crate::error::{AppError, AppResult};
use crate::notes_obsidian::obsidian::ObsidianSyncState;
use crate::player_bridge::{ActivePlayerState, EngineAWindowState};
use crate::search_ai::StaticEmbeddingModel;
use crate::windowing::BackdropStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Subsystem {
    Pip,
    Downloads,
    Scheduler,
    Obsidian,
    Clipboard,
    HttpServer,
}

#[derive(Debug, Clone)]
pub struct TaskTokens {
    pub root: CancellationToken,
    pub pip: Arc<RwLock<CancellationToken>>,
    pub downloads: Arc<RwLock<CancellationToken>>,
    pub scheduler: Arc<RwLock<CancellationToken>>,
    pub obsidian: Arc<RwLock<CancellationToken>>,
    pub clipboard: Arc<RwLock<CancellationToken>>,
    pub http_server: Arc<RwLock<CancellationToken>>,
}

impl TaskTokens {
    pub fn new() -> Self {
        let root = CancellationToken::new();
        Self {
            pip: Arc::new(RwLock::new(root.child_token())),
            downloads: Arc::new(RwLock::new(root.child_token())),
            scheduler: Arc::new(RwLock::new(root.child_token())),
            obsidian: Arc::new(RwLock::new(root.child_token())),
            clipboard: Arc::new(RwLock::new(root.child_token())),
            http_server: Arc::new(RwLock::new(root.child_token())),
            root,
        }
    }

    pub fn child_token(&self) -> CancellationToken {
        self.root.child_token()
    }

    pub fn subsystem(&self, subsystem: Subsystem) -> CancellationToken {
        self.slot(subsystem)
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn subsystem_child(&self, subsystem: Subsystem) -> CancellationToken {
        self.subsystem(subsystem).child_token()
    }

    pub fn cancel_subsystem(&self, subsystem: Subsystem) {
        self.slot(subsystem)
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .cancel();
    }

    pub fn reset_subsystem(&self, subsystem: Subsystem) -> CancellationToken {
        let mut guard = self
            .slot(subsystem)
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        guard.cancel();
        let next = self.root.child_token();
        *guard = next.clone();
        next
    }

    pub fn cancel_all(&self) {
        self.root.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.root.is_cancelled()
    }

    fn slot(&self, subsystem: Subsystem) -> &Arc<RwLock<CancellationToken>> {
        match subsystem {
            Subsystem::Pip => &self.pip,
            Subsystem::Downloads => &self.downloads,
            Subsystem::Scheduler => &self.scheduler,
            Subsystem::Obsidian => &self.obsidian,
            Subsystem::Clipboard => &self.clipboard,
            Subsystem::HttpServer => &self.http_server,
        }
    }
}

impl Default for TaskTokens {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloaderSettings {
    pub max_bandwidth_kbps: u64,
    pub night_window_enabled: bool,
    pub night_start_hour: u8,
    pub night_end_hour: u8,
    pub pause_on_metered: bool,
    pub archive_dir: PathBuf,
    pub max_concurrent: usize,
}

impl DownloaderSettings {
    pub fn is_download_window_open(&self, now: DateTime<Local>) -> bool {
        if !self.night_window_enabled {
            return true;
        }
        crate::downloader::scheduler::is_hour_in_window(
            now.hour() as u8,
            self.night_start_hour,
            self.night_end_hour,
        )
    }
}

impl Default for DownloaderSettings {
    fn default() -> Self {
        let archive_dir = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Lectra")
            .join("archives");

        Self {
            max_bandwidth_kbps: 0,
            night_window_enabled: false,
            night_start_hour: 23,
            night_end_hour: 6,
            pause_on_metered: true,
            archive_dir,
            max_concurrent: 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppState {
    pub data_dir: PathBuf,
    pub db: Database,
    pub credentials: Arc<dyn CredentialStore>,
    pub tokens: TaskTokens,
    pub account_operation: Arc<tokio::sync::Mutex<()>>,
    pub shortcut_lock: Arc<AtomicBool>,
    pub pairing_token: Arc<RwLock<String>>,
    pub downloader_settings: Arc<RwLock<DownloaderSettings>>,
    pub downloader: Arc<DownloaderRuntime>,
    pub discord: Arc<DiscordPresenceManager>,
    pub obsidian: Arc<ObsidianSyncState>,
    pub embedder: Arc<StaticEmbeddingModel>,
    pub backdrop_status: Arc<RwLock<BackdropStatus>>,
    pub player: Arc<RwLock<ActivePlayerState>>,
    pub player_window_operation: Arc<tokio::sync::Mutex<EngineAWindowState>>,
}

impl AppState {
    pub fn new(data_dir: PathBuf) -> AppResult<Self> {
        std::fs::create_dir_all(&data_dir)?;
        let db = Database::open(&data_dir.join("lectra.db"))?;
        Ok(Self::with_database(
            data_dir,
            db,
            Arc::new(WindowsKeyringStore),
        ))
    }

    pub fn new_in_memory(data_dir: PathBuf) -> AppResult<Self> {
        let db = Database::open_in_memory()?;
        Ok(Self::with_database(
            data_dir,
            db,
            Arc::new(InMemoryCredentialStore::new()),
        ))
    }

    fn with_database(
        data_dir: PathBuf,
        db: Database,
        credentials: Arc<dyn CredentialStore>,
    ) -> Self {
        let downloader_settings = DownloaderSettings {
            archive_dir: data_dir.join("archives"),
            ..DownloaderSettings::default()
        };
        let embedder = Arc::new(StaticEmbeddingModel::load_default(&data_dir));

        Self {
            data_dir,
            db,
            credentials,
            tokens: TaskTokens::new(),
            account_operation: Arc::new(tokio::sync::Mutex::new(())),
            shortcut_lock: Arc::new(AtomicBool::new(false)),
            pairing_token: Arc::new(RwLock::new(generate_pairing_token())),
            downloader_settings: Arc::new(RwLock::new(downloader_settings)),
            downloader: Arc::new(DownloaderRuntime::new()),
            discord: Arc::new(DiscordPresenceManager::new()),
            obsidian: Arc::new(ObsidianSyncState::new()),
            embedder,
            backdrop_status: Arc::new(RwLock::new(BackdropStatus::fallback())),
            player: Arc::new(RwLock::new(ActivePlayerState::default())),
            player_window_operation: Arc::new(tokio::sync::Mutex::new(
                EngineAWindowState::default(),
            )),
        }
    }

    pub fn shutdown_all(&self) {
        self.tokens.cancel_all();
        self.discord.shutdown();
    }

    pub fn is_shortcut_locked(&self) -> bool {
        self.shortcut_lock.load(Ordering::SeqCst)
    }

    pub fn set_shortcut_locked(&self, locked: bool) {
        self.shortcut_lock.store(locked, Ordering::SeqCst);
    }

    pub fn backdrop_status(&self) -> BackdropStatus {
        self.backdrop_status
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_backdrop_status(&self, status: BackdropStatus) {
        let mut guard = self
            .backdrop_status
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = status;
    }

    pub fn current_pairing_token(&self) -> AppResult<String> {
        self.pairing_token
            .read()
            .map(|token| token.clone())
            .map_err(|err| AppError::Encryption(format!("pairing token lock poisoned: {err}")))
    }

    pub fn rotate_pairing_token(&self) -> AppResult<String> {
        let next = generate_pairing_token();
        let mut guard = self
            .pairing_token
            .write()
            .map_err(|err| AppError::Encryption(format!("pairing token lock poisoned: {err}")))?;
        *guard = next.clone();
        Ok(next)
    }
}

fn generate_pairing_token() -> String {
    let mut hasher = Sha256::new();
    hasher.update(Uuid::new_v4().as_bytes());
    hasher.update(Uuid::new_v4().as_bytes());
    hasher.update(Uuid::new_v4().as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_data_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("lectra-state-{label}-{}", Uuid::new_v4()))
    }

    #[test]
    fn shutdown_all_cascades_to_all_subsystems_and_children() {
        let dir = temp_data_dir("shutdown");
        let state = AppState::new(dir.clone()).unwrap();

        let subsystems = [
            Subsystem::Pip,
            Subsystem::Downloads,
            Subsystem::Scheduler,
            Subsystem::Obsidian,
            Subsystem::Clipboard,
            Subsystem::HttpServer,
        ];

        let subsystem_tokens: Vec<_> = subsystems
            .iter()
            .map(|&s| {
                (
                    s,
                    state.tokens.subsystem(s),
                    state.tokens.subsystem_child(s),
                )
            })
            .collect();
        let ad_hoc = state.tokens.child_token();

        for (_, sub, child) in &subsystem_tokens {
            assert!(!sub.is_cancelled());
            assert!(!child.is_cancelled());
        }
        assert!(!ad_hoc.is_cancelled());

        state.shutdown_all();

        assert!(state.tokens.is_cancelled());
        assert!(ad_hoc.is_cancelled());
        for (kind, sub, child) in &subsystem_tokens {
            assert!(sub.is_cancelled(), "subsystem {kind:?} should be cancelled");
            assert!(
                child.is_cancelled(),
                "child of {kind:?} should be cancelled"
            );
        }

        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_subsystem_restarts_target_without_cancelling_others() {
        let tokens = TaskTokens::new();
        let old_pip = tokens.subsystem(Subsystem::Pip);
        let old_pip_worker = tokens.subsystem_child(Subsystem::Pip);
        let obsidian = tokens.subsystem(Subsystem::Obsidian);

        let new_pip = tokens.reset_subsystem(Subsystem::Pip);

        assert!(old_pip.is_cancelled());
        assert!(old_pip_worker.is_cancelled());
        assert!(!new_pip.is_cancelled());
        assert!(!obsidian.is_cancelled());

        tokens.cancel_all();
        assert!(new_pip.is_cancelled());
        assert!(obsidian.is_cancelled());

        let post_shutdown = tokens.reset_subsystem(Subsystem::Pip);
        assert!(post_shutdown.is_cancelled());
    }

    #[test]
    fn rotate_pairing_token_produces_distinct_64_char_hex_tokens() {
        let state = AppState::new_in_memory(temp_data_dir("pairing")).unwrap();

        let initial = state.current_pairing_token().unwrap();
        let rotated = state.rotate_pairing_token().unwrap();
        let current = state.current_pairing_token().unwrap();

        assert_eq!(initial.len(), 64);
        assert_eq!(rotated.len(), 64);
        assert!(initial.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(rotated.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(initial, rotated);
        assert_eq!(rotated, current);
    }

    #[test]
    fn shortcut_lock_and_default_settings_behave_as_expected() {
        let state = AppState::new_in_memory(temp_data_dir("defaults")).unwrap();

        assert!(!state.is_shortcut_locked());
        state.set_shortcut_locked(true);
        assert!(state.is_shortcut_locked());

        let defaults = DownloaderSettings::default();
        assert!(defaults
            .archive_dir
            .ends_with(PathBuf::from("Lectra").join("archives")));
        assert!(defaults.pause_on_metered);
        assert!(defaults.max_concurrent >= 1);
    }

    #[test]
    fn night_window_handles_overnight_and_same_day_ranges() {
        use chrono::TimeZone;

        let at_hour = |h: u32| Local.with_ymd_and_hms(2026, 1, 15, h, 30, 0).unwrap();

        let mut settings = DownloaderSettings::default();
        assert!(settings.is_download_window_open(at_hour(14)));

        settings.night_window_enabled = true;
        settings.night_start_hour = 23;
        settings.night_end_hour = 6;
        assert!(settings.is_download_window_open(at_hour(23)));
        assert!(settings.is_download_window_open(at_hour(2)));
        assert!(!settings.is_download_window_open(at_hour(6)));
        assert!(!settings.is_download_window_open(at_hour(14)));

        settings.night_start_hour = 1;
        settings.night_end_hour = 5;
        assert!(settings.is_download_window_open(at_hour(3)));
        assert!(!settings.is_download_window_open(at_hour(0)));
        assert!(!settings.is_download_window_open(at_hour(5)));
    }
}
