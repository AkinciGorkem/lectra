use std::sync::{Mutex, PoisonError};

use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use serde::{Deserialize, Serialize};

use crate::error::AppResult;
use crate::state::AppState;

pub const LECTRA_DISCORD_APP_ID: &str = "1348000000000000000";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordPresenceStatusDto {
    pub enabled: bool,
    pub connected: bool,
}

#[derive(Debug, Default)]
struct DiscordPresenceInner {
    enabled: bool,
    connected: bool,
    client: Option<DiscordIpcClient>,
}

#[derive(Debug, Default)]
pub struct DiscordPresenceManager {
    inner: Mutex<DiscordPresenceInner>,
}

impl DiscordPresenceManager {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn status(&self) -> DiscordPresenceStatusDto {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        DiscordPresenceStatusDto {
            enabled: guard.enabled,
            connected: guard.connected,
        }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .enabled
    }

    pub fn set_enabled(&self, enabled: bool) -> DiscordPresenceStatusDto {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);

        if !enabled {
            guard.enabled = false;
            disconnect_inner(&mut guard);
            return DiscordPresenceStatusDto {
                enabled: false,
                connected: false,
            };
        }

        guard.enabled = true;
        if !guard.connected {
            try_connect_inner(&mut guard);
        }

        DiscordPresenceStatusDto {
            enabled: guard.enabled,
            connected: guard.connected,
        }
    }

    pub fn update_activity(&self, details: &str, state_text: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.enabled {
            return;
        }

        if !guard.connected {
            try_connect_inner(&mut guard);
        }

        let Some(client) = guard.client.as_mut() else {
            return;
        };

        let mut payload = activity::Activity::new();
        let trimmed_details = details.trim();
        if !trimmed_details.is_empty() {
            payload = payload.details(trimmed_details);
        }
        let trimmed_state = state_text.trim();
        if !trimmed_state.is_empty() {
            payload = payload.state(trimmed_state);
        }

        if let Err(err) = client.set_activity(payload) {
            tracing::debug!(
                error = %err,
                "failed to update Discord Rich Presence activity; resetting IPC connection"
            );
            disconnect_inner(&mut guard);
        }
    }

    pub fn shutdown(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        disconnect_inner(&mut guard);
    }
}

fn try_connect_inner(inner: &mut DiscordPresenceInner) {
    let mut client = DiscordIpcClient::new(LECTRA_DISCORD_APP_ID);
    match client.connect() {
        Ok(()) => {
            inner.client = Some(client);
            inner.connected = true;
            tracing::info!("connected to Discord Rich Presence IPC");
        }
        Err(err) => {
            tracing::debug!(
                error = %err,
                "Discord desktop client unavailable; Rich Presence remains disconnected"
            );
            inner.client = None;
            inner.connected = false;
        }
    }
}

fn disconnect_inner(inner: &mut DiscordPresenceInner) {
    if let Some(mut client) = inner.client.take() {
        let _ = client.clear_activity();
        let _ = client.close();
    }
    inner.connected = false;
}

#[tauri::command]
pub fn set_discord_presence_enabled(
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> AppResult<DiscordPresenceStatusDto> {
    Ok(state.discord.set_enabled(enabled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_presence_is_disabled_by_default_and_noop_when_disabled() {
        let manager = DiscordPresenceManager::new();
        assert!(!manager.is_enabled());
        assert_eq!(
            manager.status(),
            DiscordPresenceStatusDto {
                enabled: false,
                connected: false,
            }
        );

        manager.update_activity("Rust Systems", "12. Ownership");
        assert_eq!(
            manager.status(),
            DiscordPresenceStatusDto {
                enabled: false,
                connected: false,
            }
        );
    }

    #[test]
    fn discord_presence_opt_in_and_disable_handle_absent_client_gracefully() {
        let manager = DiscordPresenceManager::new();

        let enabled_status = manager.set_enabled(true);
        assert!(enabled_status.enabled);

        manager.update_activity("Rust Systems", "12. Ownership");

        let disabled_status = manager.set_enabled(false);
        assert_eq!(
            disabled_status,
            DiscordPresenceStatusDto {
                enabled: false,
                connected: false,
            }
        );
        assert!(!manager.is_enabled());
    }
}
