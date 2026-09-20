export const SESSION_OR_CLOUDFLARE_CHALLENGE_CODE = 'SESSION_OR_CLOUDFLARE_CHALLENGE';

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
