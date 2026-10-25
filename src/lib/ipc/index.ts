import { Channel, invoke } from '@tauri-apps/api/core';
import type {
	AccountDto,
	AccountType,
	BackdropStatus,
	DownloadRequestDto,
	DownloaderSettingsDto,
	LogicalRect,
	MissingFilesAuditReport,
	MountedLectureDto,
	PlaybackTickResult,
	PlayerAction,
	QueueAction,
	QueueTelemetryDto,
	RelocateArchiveReport,
	SyncProgress,
	TranscodeResultDto,
	VaultToggleReport
} from '../types';

export const WEBVIEW_READY_EVENT = 'lectra://webview-ready';
export const ACCOUNT_AUTHENTICATED_EVENT = 'lectra://account-authenticated';
export const PLAYER_CONTROL_EVENT = 'lectra://player-control';
export const SMTC_COMMAND_EVENT = 'lectra://smtc-command';
export const SHORTCUT_LOCK_CHANGED_EVENT = 'lectra://shortcut-lock-changed';
export const PIP_HOVER_EVENT = 'lectra://pip-hover';
export const PIP_STATE_EVENT = 'lectra://pip-state';
export const PIP_SYNC_EVENT = 'lectra://pip-sync';
export const PIP_READY_EVENT = 'lectra://pip-ready';
export const TRAY_TOGGLE_PIP_EVENT = 'lectra://tray-toggle-pip';
export const TRAY_TOGGLE_DOWNLOADS_EVENT = 'lectra://tray-toggle-downloads';

export interface OpenLoginWebviewArgs {
	label: string;
	accountType: AccountType;
	portalSubdomain?: string;
}

export function getWindowBackdropStatus(): Promise<BackdropStatus> {
	return invoke<BackdropStatus>('get_window_backdrop_status');
}

export function listAccounts(): Promise<AccountDto[]> {
	return invoke<AccountDto[]>('list_accounts');
}

export function openLoginWebview(args: OpenLoginWebviewArgs): Promise<AccountDto> {
	const trimmedSubdomain = args.portalSubdomain?.trim();
	return invoke<AccountDto>('open_login_webview', {
		label: args.label,
		accountType: args.accountType,
		portalSubdomain: trimmedSubdomain ? trimmedSubdomain : null
	});
}

export function removeAccount(accountId: string): Promise<void> {
	return invoke<void>('remove_account', { accountId });
}

export function syncAccountLibrary(
	accountId: string,
	onProgress: (progress: SyncProgress) => void
): Promise<SyncProgress> {
	const channel = new Channel<SyncProgress>(onProgress);
	return invoke<SyncProgress>('sync_account_library', {
		accountId,
		onProgress: channel
	});
}

export function mountCourseLecture(
	lectureId: number,
	rect: LogicalRect,
	forceH264 = false
): Promise<MountedLectureDto> {
	return invoke<MountedLectureDto>('mount_course_lecture', {
		lectureId,
		rect,
		forceH264
	});
}

export function resizeChildPlayer(rect: LogicalRect): Promise<void> {
	return invoke<void>('resize_child_player', { rect });
}

export function setChildPlayerVisibility(visible: boolean): Promise<void> {
	return invoke<void>('set_child_player_visibility', { visible });
}

export function playerControl(action: PlayerAction): Promise<void> {
	return invoke<void>('player_control', { action });
}

export function recordPlaybackTick(
	lectureId: number,
	positionSec: number,
	deltaWatchedSec: number
): Promise<PlaybackTickResult> {
	return invoke<PlaybackTickResult>('record_playback_tick', {
		lectureId,
		positionSec,
		deltaWatchedSec
	});
}

export function setShortcutLock(locked: boolean): Promise<boolean> {
	return invoke<boolean>('set_shortcut_lock', { locked });
}

export function togglePipMode(enabled: boolean): Promise<boolean> {
	return invoke<boolean>('toggle_pip_mode', { enabled });
}

export function enqueueDownload(request: DownloadRequestDto): Promise<number[]> {
	return invoke<number[]>('enqueue_download', { request });
}

export function controlDownloadItem(lectureId: number, action: QueueAction): Promise<void> {
	return invoke<void>('control_download_item', { lectureId, action });
}

export function configureDownloader(
	settings: DownloaderSettingsDto
): Promise<DownloaderSettingsDto> {
	return invoke<DownloaderSettingsDto>('configure_downloader', { settings });
}

export function subscribeDownloadTelemetry(
	onTelemetry: (telemetry: QueueTelemetryDto) => void
): Promise<void> {
	const channel = new Channel<QueueTelemetryDto>(onTelemetry);
	return invoke<void>('subscribe_download_telemetry', {
		onTelemetry: channel
	});
}

export function listDownloadQueue(): Promise<QueueTelemetryDto> {
	return invoke<QueueTelemetryDto>('list_download_queue');
}

export function getDownloaderSettings(): Promise<DownloaderSettingsDto> {
	return invoke<DownloaderSettingsDto>('get_downloader_settings');
}

export function auditMissingOfflineFiles(courseId?: number): Promise<MissingFilesAuditReport> {
	return invoke<MissingFilesAuditReport>('audit_missing_offline_files', {
		courseId: courseId ?? null
	});
}

export function relocateArchiveDirectory(newPath: string): Promise<RelocateArchiveReport> {
	return invoke<RelocateArchiveReport>('relocate_archive_directory', { newPath });
}

export function toggleCourseVaultEncryption(
	courseId: number,
	passphrase: string
): Promise<VaultToggleReport> {
	return invoke<VaultToggleReport>('toggle_course_vault_encryption', {
		courseId,
		passphrase
	});
}

export function transcodeLectureHevc(lectureId: number): Promise<TranscodeResultDto> {
	return invoke<TranscodeResultDto>('transcode_lecture_hevc', { lectureId });
}
