import { isTauri } from '@tauri-apps/api/core';
import { mountCourseLecture, playerControl, recordPlaybackTick } from '../ipc';
import {
	formatAppError,
	type LogicalRect,
	type MountedLectureDto,
	type PlayerAction
} from '../types';

export const MIN_PLAYBACK_RATE = 0.75;
export const MAX_PLAYBACK_RATE = 2.5;
export const PLAYBACK_RATE_PRESETS = [0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5] as const;

const TICK_THROTTLE_MS = 5000;
const MAX_TICK_DELTA_SEC = 60;

function clamp(value: number, min: number, max: number): number {
	return Math.min(max, Math.max(min, value));
}

function clampPosition(sec: number, durationSec: number): number {
	if (!Number.isFinite(sec)) {
		return 0;
	}
	const nonNegative = Math.max(0, sec);
	return durationSec > 0 ? Math.min(nonNegative, durationSec) : nonNegative;
}

export class PlayerStore {
	readonly ratePresets = PLAYBACK_RATE_PRESETS;

	mounted = $state<MountedLectureDto | null>(null);
	isPlaying = $state(false);
	currentTimeSec = $state(0);
	durationSec = $state(0);
	playbackRate = $state(1.0);
	volume = $state(1.0);
	muted = $state(false);
	loopA = $state<number | null>(null);
	loopB = $state<number | null>(null);
	forceH264 = $state(false);
	errorMessage = $state<string | null>(null);
	mounting = $state(false);

	private pendingWatchedSec = 0;
	private lastTickSentAtMs = 0;
	private tickInFlight = false;

	private async dispatchControl(action: PlayerAction): Promise<void> {
		if (!isTauri()) {
			return;
		}
		try {
			await playerControl(action);
		} catch (err: unknown) {
			this.errorMessage = formatAppError(err);
		}
	}

	private resetTickThrottle(): void {
		this.pendingWatchedSec = 0;
		this.lastTickSentAtMs = Date.now();
		this.tickInFlight = false;
	}

	dismissError(): void {
		this.errorMessage = null;
	}

	setError(message: string): void {
		this.errorMessage = message;
	}

	syncPlaying(playing: boolean): void {
		this.isPlaying = playing;
	}

	syncDuration(durationSec: number): void {
		if (Number.isFinite(durationSec) && durationSec >= 0) {
			this.durationSec = durationSec;
		}
	}

	syncCurrentTime(sec: number): void {
		this.currentTimeSec = clampPosition(sec, this.durationSec);
	}

	syncRate(rate: number): void {
		if (Number.isFinite(rate)) {
			this.playbackRate = clamp(rate, MIN_PLAYBACK_RATE, MAX_PLAYBACK_RATE);
		}
	}

	syncVolume(volume: number): void {
		if (Number.isFinite(volume)) {
			this.volume = clamp(volume, 0, 1);
		}
	}

	syncMuted(muted: boolean): void {
		this.muted = muted;
	}

	syncLoop(startSec: number | null, endSec: number | null): void {
		this.loopA = startSec !== null && Number.isFinite(startSec) ? Math.max(0, startSec) : null;
		this.loopB = endSec !== null && Number.isFinite(endSec) ? Math.max(0, endSec) : null;
	}

	async mountLecture(lectureId: number, rect: LogicalRect): Promise<MountedLectureDto | null> {
		if (!isTauri()) {
			return null;
		}

		this.mounting = true;
		this.errorMessage = null;

		try {
			const dto = await mountCourseLecture(lectureId, rect, this.forceH264);
			this.mounted = dto;
			this.forceH264 = dto.force_h264;
			this.isPlaying = false;
			this.currentTimeSec = Math.max(0, dto.last_position_sec);
			this.durationSec = Math.max(0, dto.duration_sec);
			this.loopA = null;
			this.loopB = null;
			this.resetTickThrottle();
			return dto;
		} catch (err: unknown) {
			this.mounted = null;
			this.isPlaying = false;
			this.errorMessage = formatAppError(err);
			return null;
		} finally {
			this.mounting = false;
		}
	}

	async togglePlay(): Promise<void> {
		if (isTauri()) {
			await this.dispatchControl({ kind: 'toggle_play' });
			return;
		}
		this.isPlaying = !this.isPlaying;
	}

	async seekTo(sec: number): Promise<void> {
		const target = clampPosition(sec, this.durationSec);
		this.currentTimeSec = target;
		await this.dispatchControl({ kind: 'seek', position_sec: target });
	}

	async seekBy(delta: number): Promise<void> {
		if (!Number.isFinite(delta)) {
			return;
		}
		if (isTauri()) {
			await this.dispatchControl({ kind: 'seek_relative', delta_sec: delta });
			return;
		}
		this.currentTimeSec = clampPosition(this.currentTimeSec + delta, this.durationSec);
	}

	async setRate(rate: number): Promise<void> {
		if (!Number.isFinite(rate)) {
			return;
		}
		const clamped = clamp(rate, MIN_PLAYBACK_RATE, MAX_PLAYBACK_RATE);
		this.playbackRate = clamped;
		await this.dispatchControl({ kind: 'set_rate', rate: clamped });
	}

	async setVolume(volume: number): Promise<void> {
		if (!Number.isFinite(volume)) {
			return;
		}
		const clamped = clamp(volume, 0, 1);
		this.volume = clamped;
		await this.dispatchControl({ kind: 'set_volume', volume: clamped });
	}

	async toggleMute(): Promise<void> {
		if (isTauri()) {
			await this.dispatchControl({ kind: 'toggle_mute' });
			return;
		}
		this.muted = !this.muted;
	}

	async setLoopA(sec: number | null): Promise<void> {
		const nextA = sec === null ? null : clampPosition(sec, this.durationSec);
		const nextB = nextA !== null && this.loopB !== null && this.loopB <= nextA ? null : this.loopB;
		this.errorMessage = null;
		this.loopA = nextA;
		this.loopB = nextB;
		await this.dispatchControl({ kind: 'set_loop', start_sec: nextA, end_sec: nextB });
	}

	async setLoopB(sec: number | null): Promise<void> {
		const nextB = sec === null ? null : clampPosition(sec, this.durationSec);
		if (nextB !== null && this.loopA !== null && nextB <= this.loopA) {
			this.errorMessage = 'Loop end (B) must be after loop start (A).';
			return;
		}
		this.errorMessage = null;
		this.loopB = nextB;
		await this.dispatchControl({ kind: 'set_loop', start_sec: this.loopA, end_sec: nextB });
	}

	async clearLoop(): Promise<void> {
		this.errorMessage = null;
		this.loopA = null;
		this.loopB = null;
		await this.dispatchControl({ kind: 'set_loop', start_sec: null, end_sec: null });
	}

	async toggleForceH264(rect: LogicalRect): Promise<MountedLectureDto | null> {
		const nextForceH264 = !this.forceH264;
		this.forceH264 = nextForceH264;
		this.errorMessage = null;

		const current = this.mounted;
		if (!current || !isTauri()) {
			return current;
		}

		const resumePosition = this.currentTimeSec;
		this.mounting = true;
		try {
			const dto = await mountCourseLecture(current.lecture_id, rect, nextForceH264);
			this.mounted = dto;
			this.forceH264 = dto.force_h264;
			this.currentTimeSec = resumePosition;
			this.durationSec = Math.max(this.durationSec, dto.duration_sec);
			return dto;
		} catch (err: unknown) {
			this.forceH264 = !nextForceH264;
			this.errorMessage = formatAppError(err);
			return null;
		} finally {
			this.mounting = false;
		}
	}

	handleTimeUpdate(currentSec: number, deltaSec: number): void {
		if (!Number.isFinite(currentSec)) {
			return;
		}
		this.currentTimeSec = Math.max(0, currentSec);

		const activeLecture = this.mounted;
		if (!activeLecture || !isTauri()) {
			return;
		}

		if (Number.isFinite(deltaSec) && deltaSec > 0) {
			this.pendingWatchedSec = Math.min(MAX_TICK_DELTA_SEC, this.pendingWatchedSec + deltaSec);
		}

		const now = Date.now();
		if (this.lastTickSentAtMs === 0) {
			this.lastTickSentAtMs = now;
			return;
		}
		if (this.tickInFlight || now - this.lastTickSentAtMs < TICK_THROTTLE_MS) {
			return;
		}

		const lectureId = activeLecture.lecture_id;
		const positionSec = Math.floor(Math.max(0, currentSec));
		const deltaWatchedSec = Math.min(MAX_TICK_DELTA_SEC, Math.round(this.pendingWatchedSec));

		this.pendingWatchedSec = 0;
		this.lastTickSentAtMs = now;
		this.tickInFlight = true;

		void recordPlaybackTick(lectureId, positionSec, deltaWatchedSec)
			.catch((err: unknown) => {
				this.pendingWatchedSec = Math.min(
					MAX_TICK_DELTA_SEC,
					this.pendingWatchedSec + deltaWatchedSec
				);
				this.errorMessage = formatAppError(err);
			})
			.finally(() => {
				this.tickInFlight = false;
			});
	}
}

export const playerStore = new PlayerStore();
