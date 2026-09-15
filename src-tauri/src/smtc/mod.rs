use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

use crate::error::{AppError, AppResult};
use crate::player_bridge::{self, PlayerAction, PLAYER_CONTROL_EVENT};
use crate::state::AppState;

#[cfg(target_os = "windows")]
use windows::core::HSTRING;
#[cfg(target_os = "windows")]
use windows::Foundation::TypedEventHandler;
#[cfg(target_os = "windows")]
use windows::Media::Playback::MediaPlayer;
#[cfg(target_os = "windows")]
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
    SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
};

pub const SMTC_COMMAND_EVENT: &str = "lectra://smtc-command";
pub const SHORTCUT_LOCK_CHANGED_EVENT: &str = "lectra://shortcut-lock-changed";
const UI_EVENT_TARGETS: [&str; 2] = ["main", "pip"];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtcMetadata {
    pub title: String,
    pub subtitle: String,
    pub is_playing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmtcCommand {
    Play,
    Pause,
    Next,
    Previous,
}

impl SmtcCommand {
    pub const fn to_player_action(self) -> Option<PlayerAction> {
        match self {
            Self::Play => Some(PlayerAction::Play),
            Self::Pause => Some(PlayerAction::Pause),
            Self::Next | Self::Previous => None,
        }
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn from_winrt_button(button: SystemMediaTransportControlsButton) -> Option<Self> {
        match button {
            SystemMediaTransportControlsButton::Play => Some(Self::Play),
            SystemMediaTransportControlsButton::Pause => Some(Self::Pause),
            SystemMediaTransportControlsButton::Next => Some(Self::Next),
            SystemMediaTransportControlsButton::Previous => Some(Self::Previous),
            _ => None,
        }
    }
}

pub fn gate_media_command<T>(shortcut_lock: &AtomicBool, command: T) -> Option<T> {
    if shortcut_lock.load(Ordering::SeqCst) {
        None
    } else {
        Some(command)
    }
}

fn route_smtc_command<FSmtc, FPlayer>(
    shortcut_lock: &AtomicBool,
    command: SmtcCommand,
    on_smtc: FSmtc,
    on_player_action: FPlayer,
) -> bool
where
    FSmtc: FnOnce(SmtcCommand),
    FPlayer: FnOnce(PlayerAction),
{
    let Some(command) = gate_media_command(shortcut_lock, command) else {
        return false;
    };

    on_smtc(command);
    if let Some(action) = command.to_player_action() {
        on_player_action(action);
    }
    true
}

#[cfg(target_os = "windows")]
fn smtc_err(err: windows::core::Error) -> AppError {
    AppError::Windowing(format!("SMTC operation failed: {err}"))
}

fn emit_to_ui<T: Serialize + Clone>(app: &tauri::AppHandle, event: &str, payload: T) {
    for target in UI_EVENT_TARGETS {
        if let Err(err) = app.emit_to(target, event, payload.clone()) {
            tracing::warn!(target, event, error = %err, "failed to emit SMTC UI event");
        }
    }
}

#[cfg(target_os = "windows")]
fn dispatch_smtc_command(app: &tauri::AppHandle, shortcut_lock: &AtomicBool, command: SmtcCommand) {
    let dispatched = route_smtc_command(
        shortcut_lock,
        command,
        |cmd| emit_to_ui(app, SMTC_COMMAND_EVENT, cmd),
        |action| {
            if let Some(state) = app.try_state::<AppState>() {
                if let Err(err) = player_bridge::dispatch_player_action(app, &state, &action) {
                    tracing::warn!(
                        ?command,
                        error = %err,
                        "failed to dispatch player action from SMTC"
                    );
                }
            } else {
                emit_to_ui(app, PLAYER_CONTROL_EVENT, &action);
                sync_app_smtc_playback_action(app, &action);
            }
        },
    );

    if !dispatched {
        tracing::debug!(
            ?command,
            "ignoring SMTC media button while shortcut lock is active"
        );
    }
}

pub struct SmtcController {
    #[cfg(target_os = "windows")]
    player: MediaPlayer,
    #[cfg(target_os = "windows")]
    controls: SystemMediaTransportControls,
    #[cfg(target_os = "windows")]
    button_pressed_token: i64,
    metadata: RwLock<SmtcMetadata>,
    enabled: AtomicBool,
}

#[cfg(target_os = "windows")]
impl Drop for SmtcController {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.button_pressed_token);
        let _ = self.player.Close();
    }
}

impl SmtcController {
    #[cfg(target_os = "windows")]
    pub fn new(app: tauri::AppHandle, shortcut_lock: Arc<AtomicBool>) -> AppResult<Self> {
        let player = MediaPlayer::new().map_err(smtc_err)?;
        player
            .CommandManager()
            .map_err(smtc_err)?
            .SetIsEnabled(false)
            .map_err(smtc_err)?;

        let controls = player.SystemMediaTransportControls().map_err(smtc_err)?;
        controls.SetIsPlayEnabled(true).map_err(smtc_err)?;
        controls.SetIsPauseEnabled(true).map_err(smtc_err)?;
        controls.SetIsNextEnabled(true).map_err(smtc_err)?;
        controls.SetIsPreviousEnabled(true).map_err(smtc_err)?;

        let initial_enabled = !shortcut_lock.load(Ordering::SeqCst);
        controls.SetIsEnabled(initial_enabled).map_err(smtc_err)?;

        let handler = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_sender, args| {
            if let Some(args) = args.as_ref() {
                if let Ok(button) = args.Button() {
                    if let Some(command) = SmtcCommand::from_winrt_button(button) {
                        dispatch_smtc_command(&app, &shortcut_lock, command);
                    }
                }
            }
            Ok(())
        });

        let button_pressed_token = controls.ButtonPressed(&handler).map_err(smtc_err)?;

        Ok(Self {
            player,
            controls,
            button_pressed_token,
            metadata: RwLock::new(SmtcMetadata::default()),
            enabled: AtomicBool::new(initial_enabled),
        })
    }

    #[cfg(not(target_os = "windows"))]
    pub fn new(_app: tauri::AppHandle, shortcut_lock: Arc<AtomicBool>) -> AppResult<Self> {
        let initial_enabled = !shortcut_lock.load(Ordering::SeqCst);
        Ok(Self {
            metadata: RwLock::new(SmtcMetadata::default()),
            enabled: AtomicBool::new(initial_enabled),
        })
    }

    #[cfg(target_os = "windows")]
    fn apply_playback_status(&self, is_playing: bool) -> AppResult<()> {
        let status = if is_playing {
            MediaPlaybackStatus::Playing
        } else {
            MediaPlaybackStatus::Paused
        };
        self.controls.SetPlaybackStatus(status).map_err(smtc_err)
    }

    pub fn update_metadata(&self, meta: &SmtcMetadata) -> AppResult<()> {
        {
            let mut guard = self
                .metadata
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = meta.clone();
        }

        #[cfg(target_os = "windows")]
        {
            let updater = self.controls.DisplayUpdater().map_err(smtc_err)?;
            updater
                .SetType(MediaPlaybackType::Video)
                .map_err(smtc_err)?;
            let video_props = updater.VideoProperties().map_err(smtc_err)?;
            video_props
                .SetTitle(&HSTRING::from(&meta.title))
                .map_err(smtc_err)?;
            video_props
                .SetSubtitle(&HSTRING::from(&meta.subtitle))
                .map_err(smtc_err)?;
            updater.Update().map_err(smtc_err)?;
            self.apply_playback_status(meta.is_playing)?;
        }

        Ok(())
    }

    pub fn set_playing(&self, is_playing: bool) -> AppResult<()> {
        {
            let mut guard = self
                .metadata
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            guard.is_playing = is_playing;
        }

        #[cfg(target_os = "windows")]
        self.apply_playback_status(is_playing)?;

        Ok(())
    }

    pub fn toggle_playing(&self) -> AppResult<()> {
        let next_playing = {
            let mut guard = self
                .metadata
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            guard.is_playing = !guard.is_playing;
            guard.is_playing
        };

        #[cfg(target_os = "windows")]
        self.apply_playback_status(next_playing)?;

        #[cfg(not(target_os = "windows"))]
        let _ = next_playing;

        Ok(())
    }

    pub fn set_enabled(&self, enabled: bool) -> AppResult<()> {
        self.enabled.store(enabled, Ordering::SeqCst);

        #[cfg(target_os = "windows")]
        self.controls.SetIsEnabled(enabled).map_err(smtc_err)?;

        Ok(())
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn current_metadata(&self) -> SmtcMetadata {
        self.metadata
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

pub fn init_smtc(app: &tauri::AppHandle) {
    let shortcut_lock = app
        .try_state::<AppState>()
        .map(|state| Arc::clone(&state.shortcut_lock))
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

    match SmtcController::new(app.clone(), shortcut_lock) {
        Ok(controller) => {
            app.manage(controller);
            tracing::info!("System Media Transport Controls initialized");
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed to initialize System Media Transport Controls; continuing without SMTC"
            );
        }
    }
}

pub fn update_app_smtc_metadata(app: &tauri::AppHandle, meta: &SmtcMetadata) {
    if let Some(controller) = app.try_state::<SmtcController>() {
        if let Err(err) = controller.update_metadata(meta) {
            tracing::warn!(error = %err, "failed to update SMTC metadata");
        }
    }
}

pub fn sync_app_smtc_playback_action(app: &tauri::AppHandle, action: &PlayerAction) {
    let Some(controller) = app.try_state::<SmtcController>() else {
        return;
    };

    let result = match action {
        PlayerAction::Play => controller.set_playing(true),
        PlayerAction::Pause => controller.set_playing(false),
        PlayerAction::TogglePlay => controller.toggle_playing(),
        _ => Ok(()),
    };

    if let Err(err) = result {
        tracing::warn!(error = %err, "failed to sync SMTC playback status");
    }
}

pub fn register_global_media_shortcuts(app: &tauri::AppHandle) {
    let bindings = [
        ("MediaPlayPause", Shortcut::new(None, Code::MediaPlayPause)),
        (
            "Alt+Shift+Space",
            Shortcut::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::Space),
        ),
    ];

    for (label, shortcut) in bindings {
        let result =
            app.global_shortcut()
                .on_shortcut(shortcut, move |app_handle, _shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }

                    let Some(state) = app_handle.try_state::<AppState>() else {
                        return;
                    };

                    let Some(action) =
                        gate_media_command(&state.shortcut_lock, PlayerAction::TogglePlay)
                    else {
                        tracing::debug!(
                            shortcut = label,
                            "ignoring global media shortcut while shortcut lock is active"
                        );
                        return;
                    };

                    if let Err(err) =
                        player_bridge::dispatch_player_action(app_handle, &state, &action)
                    {
                        tracing::warn!(
                            shortcut = label,
                            error = %err,
                            "failed to dispatch global media shortcut action"
                        );
                    }
                });

        match result {
            Ok(()) => {
                tracing::info!(shortcut = label, "registered global media shortcut");
            }
            Err(err) => {
                tracing::warn!(
                    shortcut = label,
                    error = %err,
                    "failed to register global media shortcut; continuing without it"
                );
            }
        }
    }
}

#[tauri::command]
pub async fn set_shortcut_lock(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    locked: bool,
) -> AppResult<bool> {
    state.set_shortcut_locked(locked);

    if let Some(controller) = app.try_state::<SmtcController>() {
        if let Err(err) = controller.set_enabled(!locked) {
            tracing::warn!(
                locked,
                error = %err,
                "failed to update SMTC enabled state for shortcut lock"
            );
        }
    }

    emit_to_ui(&app, SHORTCUT_LOCK_CHANGED_EVENT, locked);
    tracing::info!(locked, "shortcut lock state updated");

    Ok(locked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smtc_controller_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<SmtcController>();
    }

    #[test]
    fn smtc_command_maps_to_expected_player_actions() {
        assert_eq!(
            SmtcCommand::Play.to_player_action(),
            Some(PlayerAction::Play)
        );
        assert_eq!(
            SmtcCommand::Pause.to_player_action(),
            Some(PlayerAction::Pause)
        );
        assert_eq!(SmtcCommand::Next.to_player_action(), None);
        assert_eq!(SmtcCommand::Previous.to_player_action(), None);
    }

    #[test]
    fn smtc_command_serializes_with_snake_case_names() {
        assert_eq!(serde_json::to_value(SmtcCommand::Play).unwrap(), "play");
        assert_eq!(serde_json::to_value(SmtcCommand::Pause).unwrap(), "pause");
        assert_eq!(serde_json::to_value(SmtcCommand::Next).unwrap(), "next");
        assert_eq!(
            serde_json::to_value(SmtcCommand::Previous).unwrap(),
            "previous"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn winrt_buttons_map_to_smtc_commands_and_ignore_unsupported_buttons() {
        assert_eq!(
            SmtcCommand::from_winrt_button(SystemMediaTransportControlsButton::Play),
            Some(SmtcCommand::Play)
        );
        assert_eq!(
            SmtcCommand::from_winrt_button(SystemMediaTransportControlsButton::Pause),
            Some(SmtcCommand::Pause)
        );
        assert_eq!(
            SmtcCommand::from_winrt_button(SystemMediaTransportControlsButton::Next),
            Some(SmtcCommand::Next)
        );
        assert_eq!(
            SmtcCommand::from_winrt_button(SystemMediaTransportControlsButton::Previous),
            Some(SmtcCommand::Previous)
        );
        assert_eq!(
            SmtcCommand::from_winrt_button(SystemMediaTransportControlsButton::Stop),
            None
        );
        assert_eq!(
            SmtcCommand::from_winrt_button(SystemMediaTransportControlsButton::Record),
            None
        );
    }

    #[test]
    fn route_smtc_command_dispatches_when_unlocked_and_drops_when_locked() {
        let lock = AtomicBool::new(false);
        let mut smtc_events = Vec::new();
        let mut player_actions = Vec::new();

        for cmd in [
            SmtcCommand::Play,
            SmtcCommand::Pause,
            SmtcCommand::Next,
            SmtcCommand::Previous,
        ] {
            let dispatched = route_smtc_command(
                &lock,
                cmd,
                |c| smtc_events.push(c),
                |a| player_actions.push(a),
            );
            assert!(dispatched);
        }

        assert_eq!(
            smtc_events,
            vec![
                SmtcCommand::Play,
                SmtcCommand::Pause,
                SmtcCommand::Next,
                SmtcCommand::Previous,
            ]
        );
        assert_eq!(
            player_actions,
            vec![PlayerAction::Play, PlayerAction::Pause]
        );

        lock.store(true, Ordering::SeqCst);
        smtc_events.clear();
        player_actions.clear();

        for cmd in [
            SmtcCommand::Play,
            SmtcCommand::Pause,
            SmtcCommand::Next,
            SmtcCommand::Previous,
        ] {
            let dispatched = route_smtc_command(
                &lock,
                cmd,
                |c| smtc_events.push(c),
                |a| player_actions.push(a),
            );
            assert!(!dispatched);
        }

        assert!(smtc_events.is_empty());
        assert!(player_actions.is_empty());
        assert_eq!(gate_media_command(&lock, PlayerAction::TogglePlay), None);

        lock.store(false, Ordering::SeqCst);
        assert_eq!(
            gate_media_command(&lock, PlayerAction::TogglePlay),
            Some(PlayerAction::TogglePlay)
        );
    }

    #[test]
    fn smtc_metadata_defaults_and_roundtrips_json() {
        let default_meta = SmtcMetadata::default();
        assert_eq!(default_meta.title, "");
        assert_eq!(default_meta.subtitle, "");
        assert!(!default_meta.is_playing);

        let meta = SmtcMetadata {
            title: "12. Ownership & Borrowing".to_string(),
            subtitle: "Rust Systems Programming".to_string(),
            is_playing: true,
        };
        let encoded = serde_json::to_string(&meta).unwrap();
        let decoded: SmtcMetadata = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, meta);
    }
}
