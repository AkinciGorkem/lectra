export const SESSION_OR_CLOUDFLARE_CHALLENGE_CODE = 'SESSION_OR_CLOUDFLARE_CHALLENGE';
export const DRM_PROTECTED_LIVE_ONLY_CODE = 'DRM_PROTECTED_LIVE_ONLY';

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
