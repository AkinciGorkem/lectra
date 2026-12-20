import { Channel, invoke } from '@tauri-apps/api/core';
import type {
	AccountDto,
	AccountType,
	AnkiExportReportDto,
	BackdropStatus,
	CourseCurriculumDto,
	CourseFilterDto,
	CourseSummaryDto,
	DiscordPresenceStatusDto,
	DownloadRequestDto,
	DownloaderSettingsDto,
	DualSubtitlesDto,
	LogicalRect,
	MissingFilesAuditReport,
	MountedLectureDto,
	NoteDto,
	NoteInputDto,
	ObsidianVaultStatusDto,
	OcrResultDto,
	PairingTokenDto,
	PlaybackTickResult,
	PlayerAction,
	PortfolioExportDto,
	QueueAction,
	QueueTelemetryDto,
	RealignmentReportDto,
	RelocateArchiveReport,
	SearchMode,
	SearchResultDto,
	StudyHeatmapDto,
	SubtitleSyncResultDto,
	SyncProgress,
	TranscodeResultDto,
	TwoPointAnchorDto,
	VaultToggleReport,
	WasmExportResultDto,
	WasmPluginInfoDto,
	WhisperModelSize,
	WhisperProgress
} from '../types';

export const WEBVIEW_READY_EVENT = 'lectra://webview-ready';
export const PLAYER_CONTROL_EVENT = 'lectra://player-control';
export const SMTC_COMMAND_EVENT = 'lectra://smtc-command';
export const SHORTCUT_LOCK_CHANGED_EVENT = 'lectra://shortcut-lock-changed';
export const PIP_HOVER_EVENT = 'lectra://pip-hover';
export const PIP_STATE_EVENT = 'lectra://pip-state';
export const PIP_SYNC_EVENT = 'lectra://pip-sync';
export const PIP_READY_EVENT = 'lectra://pip-ready';
export const TRAY_TOGGLE_PIP_EVENT = 'lectra://tray-toggle-pip';
export const TRAY_TOGGLE_DOWNLOADS_EVENT = 'lectra://tray-toggle-downloads';
export const OBSIDIAN_NOTE_UPDATED_EVENT = 'lectra://obsidian-note-updated';
export const HANDOFF_COURSE_URL_EVENT = 'lectra://handoff-course-url';
export const CLIPBOARD_COURSE_URL_EVENT = 'lectra://clipboard-course-url';

export interface OpenLoginWebviewArgs {
	label: string;
	accountType: AccountType;
	portalSubdomain?: string;
	accountId?: string;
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
		portalSubdomain: trimmedSubdomain ?? null,
		accountId: args.accountId ?? null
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

export function getDualSubtitles(
	lectureId: number,
	primaryLang: string,
	secondaryLang?: string | null
): Promise<DualSubtitlesDto> {
	const trimmedSecondary = secondaryLang?.trim();
	return invoke<DualSubtitlesDto>('get_dual_subtitles', {
		lectureId,
		primaryLang,
		secondaryLang: trimmedSecondary ? trimmedSecondary : null
	});
}

export function shiftSubtitleWaveformSync(
	lectureId: number,
	lang: string,
	twoPointAnchor: TwoPointAnchorDto
): Promise<SubtitleSyncResultDto> {
	return invoke<SubtitleSyncResultDto>('shift_subtitle_waveform_sync', {
		lectureId,
		lang,
		twoPointAnchor
	});
}

export function saveAnchoredNote(input: NoteInputDto): Promise<NoteDto> {
	return invoke<NoteDto>('save_anchored_note', {
		input: {
			id: input.id ?? null,
			lecture_id: input.lecture_id,
			position_sec: input.position_sec,
			transcript_anchor_text: input.transcript_anchor_text ?? null,
			note_type: input.note_type,
			markdown_body: input.markdown_body,
			screenshot_path: input.screenshot_path ?? null
		}
	});
}

export function realignLectureNotes(lectureId: number): Promise<RealignmentReportDto> {
	return invoke<RealignmentReportDto>('realign_lecture_notes', { lectureId });
}

export function listLectureNotes(lectureId: number): Promise<NoteDto[]> {
	return invoke<NoteDto[]>('list_lecture_notes', { lectureId });
}

export function configureObsidianVault(vaultPath: string): Promise<ObsidianVaultStatusDto> {
	return invoke<ObsidianVaultStatusDto>('configure_obsidian_vault', { vaultPath });
}

export function getObsidianStatus(): Promise<ObsidianVaultStatusDto> {
	return invoke<ObsidianVaultStatusDto>('get_obsidian_status');
}

export function captureFrameCodeOcr(
	lectureId: number,
	timestampSec: number,
	imageBytes?: number[] | null
): Promise<OcrResultDto> {
	return invoke<OcrResultDto>('capture_frame_code_ocr', {
		lectureId,
		timestampSec,
		imageBytes: imageBytes ?? null
	});
}

export function exportFlashcardsAnki(courseId: number): Promise<AnkiExportReportDto> {
	return invoke<AnkiExportReportDto>('export_flashcards_anki', { courseId });
}

export function queryCourses(filter: CourseFilterDto = {}): Promise<CourseSummaryDto[]> {
	return invoke<CourseSummaryDto[]>('query_courses', {
		filter: {
			account_id: filter.account_id ?? null,
			search: filter.search ?? null,
			drm_only: filter.drm_only ?? null,
			offline_only: filter.offline_only ?? null,
			min_rating: filter.min_rating ?? null,
			sort_by: filter.sort_by ?? null,
			limit: filter.limit ?? null,
			offset: filter.offset ?? null
		}
	});
}

export function getCourseCurriculum(
	courseId: number,
	accountId: string
): Promise<CourseCurriculumDto> {
	return invoke<CourseCurriculumDto>('get_course_curriculum', {
		courseId,
		accountId
	});
}

export function resolveHandoffLecture(accountId: string, remoteId: number): Promise<number | null> {
	return invoke<number | null>('resolve_handoff_lecture', { accountId, remoteId });
}

export function toggleSectionPruned(sectionId: number, pruned: boolean): Promise<number> {
	return invoke<number>('toggle_section_pruned', {
		sectionId,
		pruned
	});
}

export function resetCourseProgress(courseId: number, accountId: string): Promise<void> {
	return invoke<void>('reset_course_progress', {
		courseId,
		accountId
	});
}

export function updateRoadmapOrder(
	accountId: string,
	orderedCourseIds: number[]
): Promise<void> {
	return invoke<void>('update_roadmap_order', {
		accountId,
		orderedCourseIds
	});
}

export function searchLibrary(query: string, mode: SearchMode): Promise<SearchResultDto[]> {
	return invoke<SearchResultDto[]>('search_library', {
		query,
		mode
	});
}

export function runOfflineWhisper(
	lectureId: number,
	modelSize: WhisperModelSize,
	onProgress: (progress: WhisperProgress) => void
): Promise<WhisperProgress> {
	const channel = new Channel<WhisperProgress>(onProgress);
	return invoke<WhisperProgress>('run_offline_whisper', {
		lectureId,
		modelSize,
		onProgress: channel
	});
}

export function getStudyHeatmap(year: number): Promise<StudyHeatmapDto> {
	return invoke<StudyHeatmapDto>('get_study_heatmap', { year });
}

export function exportPortfolioMarkdown(courseIds: number[]): Promise<PortfolioExportDto> {
	return invoke<PortfolioExportDto>('export_portfolio_markdown', { courseIds });
}

export function recordPomodoroCompleted(courseId: number): Promise<number> {
	return invoke<number>('record_pomodoro_completed', { courseId });
}

export function generateLocalPairingToken(): Promise<PairingTokenDto> {
	return invoke<PairingTokenDto>('generate_local_pairing_token');
}

export function listWasmPlugins(): Promise<WasmPluginInfoDto[]> {
	return invoke<WasmPluginInfoDto[]>('list_wasm_plugins');
}

export function runWasmPluginExport(
	pluginId: string,
	courseId: number
): Promise<WasmExportResultDto> {
	return invoke<WasmExportResultDto>('run_wasm_plugin_export', {
		pluginId,
		courseId
	});
}

export function setDiscordPresenceEnabled(enabled: boolean): Promise<DiscordPresenceStatusDto> {
	return invoke<DiscordPresenceStatusDto>('set_discord_presence_enabled', { enabled });
}
