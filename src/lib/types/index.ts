export const SESSION_OR_CLOUDFLARE_CHALLENGE_CODE = 'SESSION_OR_CLOUDFLARE_CHALLENGE';
export const DRM_PROTECTED_LIVE_ONLY_CODE = 'DRM_PROTECTED_LIVE_ONLY';
export const DRM_BLACK_FRAME_DETECTED_CODE = 'DRM_BLACK_FRAME_DETECTED';

export interface AppErrorPayload {
	code: string;
	message: string;
}

export interface BackdropStatus {
	mica_applied: boolean;
	fallback_hex: string;
}

export type AccountType = 'personal' | 'personal_plan' | 'business' | 'gale';

export interface AccountDto {
	id: string;
	label: string;
	account_type: AccountType;
	portal_subdomain: string;
	keyring_service_key: string;
	last_sync_at: number | null;
}

export interface SyncProgress {
	account_id: string;
	stage: string;
	courses_synced: number;
	total_courses: number;
	lectures_synced: number;
	current_course_title: string | null;
	message: string;
}

export interface LogicalRect {
	x: number;
	y: number;
	width: number;
	height: number;
}

export type PlaybackEngine = 'engine_a' | 'engine_b';

export interface MountedLectureDto {
	lecture_id: number;
	course_id: number;
	title: string;
	asset_type: string;
	engine: PlaybackEngine;
	is_drm_protected: boolean;
	local_video_path: string | null;
	lecture_url: string;
	last_position_sec: number;
	duration_sec: number;
	force_h264: boolean;
	attachments_json: string;
}

export type PlayerAction =
	| { kind: 'play' }
	| { kind: 'pause' }
	| { kind: 'toggle_play' }
	| { kind: 'seek'; position_sec: number }
	| { kind: 'seek_relative'; delta_sec: number }
	| { kind: 'set_rate'; rate: number }
	| { kind: 'set_volume'; volume: number }
	| { kind: 'toggle_mute' }
	| { kind: 'set_loop'; start_sec: number | null; end_sec: number | null };

export interface PlaybackTickResult {
	lecture_id: number;
	position_sec: number;
	is_completed: boolean;
	completion_ratio: number;
	today_watched_seconds: number;
}

export interface PipHoverPayload {
	interactive: boolean;
	opacity: number;
}

export interface PipPlaybackSnapshot {
	mounted: MountedLectureDto | null;
	isPlaying: boolean;
	currentTimeSec: number;
	durationSec: number;
	playbackRate: number;
}

export type QueueStatus =
	| 'pending'
	| 'scheduled_night'
	| 'active'
	| 'paused'
	| 'completed'
	| 'failed';

export type QueueAction = 'pause' | 'resume' | 'cancel' | 'retry' | 'prioritize';

export interface DownloadRequestDto {
	course_id: number;
	account_id: string;
	lecture_ids?: number[] | null;
	section_range?: string | null;
	target_resolution?: number | null;
	include_subtitles?: boolean | null;
	include_attachments?: boolean | null;
	compress_hevc?: boolean | null;
	schedule_night?: boolean | null;
	priority?: number | null;
}

export interface DownloaderSettingsDto {
	max_bandwidth_kbps: number;
	night_window_enabled: boolean;
	night_start_hour: number;
	night_end_hour: number;
	pause_on_metered: boolean;
	archive_dir: string;
	max_concurrent: number;
}

export interface QueueItemTelemetryDto {
	queue_id: number;
	lecture_id: number;
	course_id: number;
	lecture_title: string;
	status: QueueStatus;
	bytes_downloaded: number;
	target_resolution: number;
	retry_count: number;
	last_error: string | null;
	speed_kbps: number;
}

export interface QueueTelemetryDto {
	items: QueueItemTelemetryDto[];
	active_count: number;
	pending_count: number;
	paused_for_metered: boolean;
	night_window_open: boolean;
	total_speed_kbps: number;
}

export interface MissingFilesAuditReport {
	checked_lectures: number;
	missing_lecture_ids: number[];
	recovered_lecture_ids: number[];
}

export interface RelocateArchiveReport {
	old_dir: string;
	new_dir: string;
	files_moved: number;
	lectures_updated: number;
	courses_updated: number;
}

export interface VaultToggleReport {
	course_id: number;
	encrypted: boolean;
	files_processed: number;
}

export interface TranscodeResultDto {
	lecture_id: number;
	encoder_used: string;
	original_bytes: number;
	transcoded_bytes: number;
	saved_bytes: number;
	output_path: string;
}

export interface SubtitleCueDto {
	id: number;
	lecture_id: number;
	lang: string;
	start_ms: number;
	end_ms: number;
	raw_text: string;
	repaired_text: string;
}

export interface DualSubtitlesDto {
	lecture_id: number;
	primary_lang: string;
	secondary_lang: string | null;
	primary_cues: SubtitleCueDto[];
	secondary_cues: SubtitleCueDto[];
	available_langs: string[];
}

export interface TwoPointAnchorDto {
	first_original_ms: number;
	first_target_ms: number;
	second_original_ms: number;
	second_target_ms: number;
}

export interface SubtitleSyncResultDto {
	lecture_id: number;
	lang: string;
	cues_updated: number;
	scale: number;
	offset_ms: number;
}

export type NoteType = 'note' | 'highlight' | 'ocr_code';

export interface NoteDto {
	id: string;
	course_id: number;
	lecture_id: number;
	position_sec: number;
	transcript_anchor_text: string | null;
	note_type: NoteType;
	markdown_body: string;
	screenshot_path: string | null;
	obsidian_rel_path: string | null;
	updated_at: number;
}

export interface NoteInputDto {
	id?: string | null;
	lecture_id: number;
	position_sec: number;
	transcript_anchor_text?: string | null;
	note_type: NoteType;
	markdown_body: string;
	screenshot_path?: string | null;
}

export interface NoteRealignmentEntry {
	note_id: string;
	old_position_sec: number;
	new_position_sec: number;
	similarity_score: number;
}

export interface RealignmentReportDto {
	lecture_id: number;
	notes_checked: number;
	realigned: NoteRealignmentEntry[];
}

export interface ObsidianVaultStatusDto {
	configured: boolean;
	vault_path: string | null;
	synced_notes: number;
	watching: boolean;
}

export interface ObsidianNoteUpdatedEvent {
	note_id: string;
	path: string;
}

export interface OcrResultDto {
	lecture_id: number;
	timestamp_sec: number;
	engine_used: string;
	extracted_text: string;
	saved_note_id: string | null;
}

export interface AnkiExportReportDto {
	course_id: number;
	cards_exported: number;
	tsv_path: string;
	apkg_path: string;
}

export interface ActiveSubtitlesSnapshot {
	primaryText: string | null;
	secondaryText: string | null;
	primaryLang: string;
	secondaryLang: string | undefined;
}

export interface LectureAttachmentItem {
	id: string;
	title: string;
	filename: string | null;
	url: string | null;
	assetType: string | null;
}

export type CourseSortBy =
	| 'last_accessed'
	| 'title'
	| 'duration_asc'
	| 'duration_desc'
	| 'rating_desc'
	| 'completion_desc'
	| 'roadmap_order';

export type OfflineStatus =
	| 'none'
	| 'queued'
	| 'downloading'
	| 'complete'
	| 'missing_files'
	| 'error';

export type LectureAssetType = 'Video' | 'Article' | 'Quiz' | 'CodingExercise';

export interface CourseFilterDto {
	account_id?: string | null;
	search?: string | null;
	drm_only?: boolean | null;
	offline_only?: boolean | null;
	min_rating?: number | null;
	sort_by?: CourseSortBy | null;
	limit?: number | null;
	offset?: number | null;
}

export interface CourseSummaryDto {
	id: number;
	account_id: string;
	title: string;
	instructor_name: string | null;
	thumbnail_url: string | null;
	total_duration_sec: number;
	avg_rating: number;
	completion_ratio: number;
	is_drm_flagged: boolean;
	local_vault_encrypted: boolean;
	local_storage_path: string | null;
	roadmap_order: number | null;
	last_accessed_at: number | null;
	total_lectures: number;
	completed_lectures: number;
	offline_lectures: number;
	missing_files_count: number;
	is_listed: boolean;
}

export interface LectureRowDto {
	id: number;
	section_id: number;
	course_id: number;
	account_id: string;
	object_index: number;
	title: string;
	asset_type: LectureAssetType;
	duration_sec: number;
	last_position_sec: number;
	is_completed: boolean;
	is_drm_protected: boolean;
	offline_status: OfflineStatus;
	local_video_path: string | null;
	is_listed: boolean;
}

export interface SectionCurriculumDto {
	id: number;
	course_id: number;
	account_id: string;
	object_index: number;
	title: string;
	is_pruned: boolean;
	is_listed: boolean;
	lectures: LectureRowDto[];
}

export interface CourseCurriculumDto {
	course: CourseSummaryDto;
	sections: SectionCurriculumDto[];
}

export type SearchMode = 'lexical' | 'semantic' | 'hybrid';

export type SearchMatchSource = 'fts5' | 'semantic' | 'hybrid';

export interface SearchResultDto {
	source_type: string;
	course_id: number;
	course_title: string;
	lecture_id: number;
	lecture_title: string;
	timestamp_ms: number;
	snippet: string;
	score: number;
	match_source: SearchMatchSource;
}

export type WhisperModelSize = 'tiny' | 'base' | 'small' | 'medium';

export interface WhisperProgress {
	lecture_id: number;
	stage: string;
	percent: number;
	cues_indexed: number;
	message: string;
}

export interface StudyHeatmapDayDto {
	day_iso: string;
	watched_seconds: number;
	pomodoros_completed: number;
	intensity_level: number;
}

export interface StudyHeatmapDto {
	year: number;
	total_watched_seconds: number;
	total_pomodoros: number;
	active_days: number;
	longest_streak_days: number;
	current_streak_days: number;
	days: StudyHeatmapDayDto[];
}

export interface PortfolioExportDto {
	markdown: string;
	courses_included: number;
	total_watched_seconds: number;
	total_completed_lectures: number;
	saved_path: string | null;
}

export type SmtcCommand = 'play' | 'pause' | 'next' | 'previous';

export interface PairingTokenDto {
	token: string;
	endpoint: string;
	header_name: string;
}

export interface WasmPluginInfoDto {
	id: string;
	name: string;
	version: string;
	description: string;
	source: string;
	entrypoint: string;
}

export interface WasmExportResultDto {
	plugin_id: string;
	course_id: number;
	content: string;
	saved_path: string | null;
}

export interface DiscordPresenceStatusDto {
	enabled: boolean;
	connected: boolean;
}

export interface HandoffEventPayload {
	url: string;
	title: string | null;
	course_slug: string | null;
	lecture_id: number | null;
}

export interface ParsedHandoffUrl {
	normalized_url: string;
	host: string;
	course_slug: string | null;
	lecture_id: number | null;
}

export function isAppErrorPayload(value: unknown): value is AppErrorPayload {
	if (typeof value !== 'object' || value === null) {
		return false;
	}
	if (!('code' in value) || !('message' in value)) {
		return false;
	}
	return typeof value.code === 'string' && typeof value.message === 'string';
}

export function formatAppError(err: unknown): string {
	if (isAppErrorPayload(err)) {
		return err.message;
	}
	if (err instanceof Error) {
		return err.message;
	}
	if (typeof err === 'string') {
		return err;
	}
	return 'An unexpected error occurred.';
}
