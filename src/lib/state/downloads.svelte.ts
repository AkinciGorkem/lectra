import { isTauri } from '@tauri-apps/api/core';
import {
	auditMissingOfflineFiles,
	configureDownloader,
	controlDownloadItem,
	enqueueDownload,
	getDownloaderSettings,
	listDownloadQueue,
	relocateArchiveDirectory,
	subscribeDownloadTelemetry,
	toggleCourseVaultEncryption,
	transcodeLectureHevc
} from '../ipc';
import {
	DRM_PROTECTED_LIVE_ONLY_CODE,
	formatAppError,
	isAppErrorPayload,
	type DownloadRequestDto,
	type DownloaderSettingsDto,
	type MissingFilesAuditReport,
	type QueueAction,
	type QueueTelemetryDto,
	type RelocateArchiveReport,
	type TranscodeResultDto,
	type VaultToggleReport
} from '../types';
import { overlayStore } from './overlay.svelte';

const DRAWER_OVERLAY_ID = 'downloads-drawer';
const DESKTOP_REQUIRED_MESSAGE = 'Downloads require the Lectra desktop runtime.';

const EMPTY_TELEMETRY: QueueTelemetryDto = {
	items: [],
	active_count: 0,
	pending_count: 0,
	paused_for_metered: false,
	night_window_open: false,
	total_speed_kbps: 0
};

export function formatByteSize(bytes: number): string {
	const abs = Math.abs(bytes);
	const sign = bytes < 0 ? '-' : '';
	if (abs < 1024) {
		return `${sign}${Math.round(abs)} B`;
	}
	if (abs < 1024 * 1024) {
		return `${sign}${(abs / 1024).toFixed(1)} KB`;
	}
	if (abs < 1024 * 1024 * 1024) {
		return `${sign}${(abs / (1024 * 1024)).toFixed(1)} MB`;
	}
	return `${sign}${(abs / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

export function formatSpeedKbps(kbps: number): string {
	if (kbps >= 1024) {
		return `${(kbps / 1024).toFixed(2)} MB/s`;
	}
	return `${Math.round(kbps)} KB/s`;
}

export class DownloadsStore {
	telemetry = $state<QueueTelemetryDto>(EMPTY_TELEMETRY);
	settings = $state<DownloaderSettingsDto | null>(null);
	drawerOpen = $state(false);
	auditReport = $state<MissingFilesAuditReport | null>(null);
	lastRelocateReport = $state<RelocateArchiveReport | null>(null);
	lastVaultReport = $state<VaultToggleReport | null>(null);
	lastTranscodeResult = $state<TranscodeResultDto | null>(null);
	busyAction = $state<string | null>(null);
	statusMessage = $state<string | null>(null);
	errorMessage = $state<string | null>(null);
	errorCode = $state<string | null>(null);

	isDrmError = $derived(this.errorCode === DRM_PROTECTED_LIVE_ONLY_CODE);
	activeAndPendingCount = $derived(this.telemetry.active_count + this.telemetry.pending_count);
	hasPausableItems = $derived(
		this.telemetry.items.some(
			(item) =>
				item.status === 'active' ||
				item.status === 'pending' ||
				item.status === 'scheduled_night'
		)
	);
	hasResumableItems = $derived(
		this.telemetry.items.some((item) => item.status === 'paused')
	);

	private initialized = false;
	private initPromise: Promise<void> | null = null;

	private setError(err: unknown): void {
		this.errorCode = isAppErrorPayload(err) ? err.code : null;
		this.errorMessage = formatAppError(err);
	}

	private clearFeedback(): void {
		this.errorMessage = null;
		this.errorCode = null;
		this.statusMessage = null;
	}

	private requireDesktopRuntime(): boolean {
		if (isTauri()) {
			return true;
		}
		this.errorCode = null;
		this.errorMessage = DESKTOP_REQUIRED_MESSAGE;
		return false;
	}

	dismissError(): void {
		this.errorMessage = null;
		this.errorCode = null;
	}

	dismissStatus(): void {
		this.statusMessage = null;
	}

	async init(): Promise<void> {
		if (!isTauri() || this.initialized) {
			return;
		}
		if (this.initPromise) {
			return this.initPromise;
		}

		this.initPromise = (async () => {
			try {
				const [loadedSettings] = await Promise.all([
					getDownloaderSettings(),
					subscribeDownloadTelemetry((snapshot) => {
						this.telemetry = snapshot;
					})
				]);
				this.settings = loadedSettings;
				this.initialized = true;
			} catch (err: unknown) {
				this.setError(err);
			} finally {
				this.initPromise = null;
			}
		})();

		return this.initPromise;
	}

	openDrawer(): void {
		if (this.drawerOpen) {
			return;
		}
		this.drawerOpen = true;
		overlayStore.openOverlay(DRAWER_OVERLAY_ID);
		if (isTauri()) {
			if (!this.initialized) {
				void this.init();
			} else {
				void this.refreshSnapshot();
			}
		}
	}

	closeDrawer(): void {
		if (!this.drawerOpen) {
			return;
		}
		this.drawerOpen = false;
		overlayStore.closeOverlay(DRAWER_OVERLAY_ID);
	}

	toggleDrawer(): void {
		if (this.drawerOpen) {
			this.closeDrawer();
		} else {
			this.openDrawer();
		}
	}

	private async refreshSnapshot(): Promise<void> {
		try {
			const [snapshot, loadedSettings] = await Promise.all([
				listDownloadQueue(),
				getDownloaderSettings()
			]);
			this.telemetry = snapshot;
			this.settings = loadedSettings;
		} catch (err: unknown) {
			this.setError(err);
		}
	}

	async enqueue(request: DownloadRequestDto): Promise<number[] | null> {
		if (!this.requireDesktopRuntime()) {
			return null;
		}

		this.clearFeedback();
		this.busyAction = 'enqueue';

		try {
			const lectureIds = await enqueueDownload(request);
			const noun = lectureIds.length === 1 ? 'lecture' : 'lectures';
			this.statusMessage = `Queued ${lectureIds.length} ${noun} from course #${request.course_id}.`;
			return lectureIds;
		} catch (err: unknown) {
			this.setError(err);
			return null;
		} finally {
			this.busyAction = null;
		}
	}

	async controlItem(lectureId: number, action: QueueAction): Promise<boolean> {
		if (!this.requireDesktopRuntime()) {
			return false;
		}

		this.clearFeedback();
		this.busyAction = `item:${lectureId}:${action}`;

		try {
			await controlDownloadItem(lectureId, action);
			return true;
		} catch (err: unknown) {
			this.setError(err);
			return false;
		} finally {
			this.busyAction = null;
		}
	}

	async saveSettings(settings: DownloaderSettingsDto): Promise<DownloaderSettingsDto | null> {
		if (!this.requireDesktopRuntime()) {
			return null;
		}

		this.clearFeedback();
		this.busyAction = 'settings';

		try {
			const saved = await configureDownloader(settings);
			this.settings = saved;
			this.statusMessage = 'Downloader settings saved.';
			return saved;
		} catch (err: unknown) {
			this.setError(err);
			return null;
		} finally {
			this.busyAction = null;
		}
	}

	async runMissingFilesAudit(courseId?: number): Promise<MissingFilesAuditReport | null> {
		if (!this.requireDesktopRuntime()) {
			return null;
		}

		this.clearFeedback();
		this.busyAction = 'audit';

		try {
			const report = await auditMissingOfflineFiles(courseId);
			this.auditReport = report;
			this.statusMessage = `Audit checked ${report.checked_lectures} lectures: ${report.missing_lecture_ids.length} missing, ${report.recovered_lecture_ids.length} recovered.`;
			return report;
		} catch (err: unknown) {
			this.setError(err);
			return null;
		} finally {
			this.busyAction = null;
		}
	}

	async relocateArchive(newPath: string): Promise<RelocateArchiveReport | null> {
		if (!this.requireDesktopRuntime()) {
			return null;
		}

		this.clearFeedback();
		this.busyAction = 'relocate';

		try {
			const report = await relocateArchiveDirectory(newPath);
			this.lastRelocateReport = report;
			if (this.settings) {
				this.settings = { ...this.settings, archive_dir: report.new_dir };
			} else {
				this.settings = await getDownloaderSettings();
			}
			this.statusMessage = `Relocated ${report.files_moved} files (${report.courses_updated} courses, ${report.lectures_updated} lectures updated).`;
			return report;
		} catch (err: unknown) {
			this.setError(err);
			return null;
		} finally {
			this.busyAction = null;
		}
	}

	async toggleVault(courseId: number, passphrase: string): Promise<VaultToggleReport | null> {
		if (!this.requireDesktopRuntime()) {
			return null;
		}

		this.clearFeedback();
		this.busyAction = 'vault';

		try {
			const report = await toggleCourseVaultEncryption(courseId, passphrase);
			this.lastVaultReport = report;
			const mode = report.encrypted ? 'Encrypted' : 'Decrypted';
			this.statusMessage = `${mode} course #${report.course_id} vault (${report.files_processed} files processed).`;
			return report;
		} catch (err: unknown) {
			this.setError(err);
			return null;
		} finally {
			this.busyAction = null;
		}
	}

	async transcodeHevc(lectureId: number): Promise<TranscodeResultDto | null> {
		if (!this.requireDesktopRuntime()) {
			return null;
		}

		this.clearFeedback();
		this.busyAction = `transcode:${lectureId}`;

		try {
			const result = await transcodeLectureHevc(lectureId);
			this.lastTranscodeResult = result;
			const deltaLabel =
				result.saved_bytes >= 0
					? `saved ${formatByteSize(result.saved_bytes)}`
					: `grew by ${formatByteSize(Math.abs(result.saved_bytes))}`;
			this.statusMessage = `Transcoded lecture #${result.lecture_id} using ${result.encoder_used} (${deltaLabel}).`;
			return result;
		} catch (err: unknown) {
			this.setError(err);
			return null;
		} finally {
			this.busyAction = null;
		}
	}

	async togglePauseAll(): Promise<void> {
		if (!this.requireDesktopRuntime()) {
			return;
		}

		this.clearFeedback();
		this.busyAction = 'toggle-all';

		try {
			const snapshot = await listDownloadQueue();
			this.telemetry = snapshot;

			const pausable = snapshot.items.filter(
				(item) =>
					item.status === 'active' ||
					item.status === 'pending' ||
					item.status === 'scheduled_night'
			);
			const resumable = snapshot.items.filter((item) => item.status === 'paused');

			if (pausable.length > 0) {
				for (const item of pausable) {
					await controlDownloadItem(item.lecture_id, 'pause');
				}
				const noun = pausable.length === 1 ? 'download' : 'downloads';
				this.statusMessage = `Paused ${pausable.length} ${noun}.`;
				return;
			}

			if (resumable.length > 0) {
				for (const item of resumable) {
					await controlDownloadItem(item.lecture_id, 'resume');
				}
				const noun = resumable.length === 1 ? 'download' : 'downloads';
				this.statusMessage = `Resumed ${resumable.length} ${noun}.`;
			}
		} catch (err: unknown) {
			this.setError(err);
		} finally {
			this.busyAction = null;
		}
	}
}

export const downloadsStore = new DownloadsStore();
