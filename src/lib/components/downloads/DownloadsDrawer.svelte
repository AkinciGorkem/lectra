<script lang="ts">
	import { onDestroy } from 'svelte';
	import {
		ArrowUp,
		Check,
		Download,
		Film,
		Folder,
		HardDrive,
		Lock,
		LockOpen,
		Moon,
		Pause,
		Play,
		RefreshCw,
		RotateCcw,
		Settings,
		ShieldAlert,
		ShieldCheck,
		Trash2,
		TriangleAlert,
		Wifi,
		WifiOff,
		X
	} from 'lucide-svelte';
	import { accountsStore } from '../../state/accounts.svelte';
	import {
		downloadsStore,
		formatByteSize,
		formatSpeedKbps
	} from '../../state/downloads.svelte';
	import type {
		DownloadRequestDto,
		DownloaderSettingsDto,
		QueueItemTelemetryDto,
		QueueStatus
	} from '../../types';

	type DrawerTab = 'queue' | 'settings' | 'vault';

	const MIN_VAULT_PASSPHRASE_LEN = 8;

	const QUEUE_STATUS_META: Record<QueueStatus, { label: string; badgeClass: string }> = {
		active: {
			label: 'Active',
			badgeClass:
				'border-[var(--accent-primary)]/40 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
		},
		pending: {
			label: 'Pending',
			badgeClass: 'border-white/12 bg-white/[0.06] text-[var(--text-primary)]'
		},
		scheduled_night: {
			label: 'Night Queue',
			badgeClass: 'border-[#A78BFA]/35 bg-[#A78BFA]/12 text-[#C4B5FD]'
		},
		paused: {
			label: 'Paused',
			badgeClass:
				'border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] text-[var(--status-warning)]'
		},
		completed: {
			label: 'Completed',
			badgeClass: 'border-[#6CCB5F]/35 bg-[#6CCB5F]/12 text-[var(--status-success)]'
		},
		failed: {
			label: 'Failed',
			badgeClass:
				'border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
		}
	};

	let activeTab = $state<DrawerTab>('queue');

	let enqueueCourseId = $state('');
	let enqueueAccountId = $state('');
	let enqueueSectionRange = $state('');
	let enqueueResolution = $state<720 | 1080>(1080);
	let enqueueSubtitles = $state(true);
	let enqueueAttachments = $state(true);
	let enqueueHevc = $state(false);
	let enqueueNight = $state(false);
	let enqueueValidationError = $state<string | null>(null);

	let draftBandwidthKbps = $state(0);
	let draftMaxConcurrent = $state(2);
	let draftNightEnabled = $state(false);
	let draftNightStartHour = $state(1);
	let draftNightEndHour = $state(6);
	let draftPauseOnMetered = $state(true);
	let draftArchiveDir = $state('');
	let relocatePath = $state('');
	let auditCourseId = $state('');
	let storageValidationError = $state<string | null>(null);

	let vaultCourseId = $state('');
	let vaultPassphrase = $state('');
	let vaultValidationError = $state<string | null>(null);

	const telemetry = $derived(downloadsStore.telemetry);
	const settings = $derived(downloadsStore.settings);
	const isBusy = $derived(downloadsStore.busyAction !== null);

	const nightWindowRangeLabel = $derived(
		`${formatHour(settings?.night_start_hour ?? 1)}–${formatHour(settings?.night_end_hour ?? 6)}`
	);
	const draftNightWindowLabel = $derived(
		`${formatHour(draftNightStartHour)}–${formatHour(draftNightEndHour)}`
	);

	$effect(() => {
		const loaded = downloadsStore.settings;
		if (!loaded) {
			return;
		}
		draftBandwidthKbps = loaded.max_bandwidth_kbps;
		draftMaxConcurrent = loaded.max_concurrent;
		draftNightEnabled = loaded.night_window_enabled;
		draftNightStartHour = loaded.night_start_hour;
		draftNightEndHour = loaded.night_end_hour;
		draftPauseOnMetered = loaded.pause_on_metered;
		draftArchiveDir = loaded.archive_dir;
	});

	$effect(() => {
		const activeAccount = accountsStore.activeAccountId;
		if (activeAccount && enqueueAccountId.trim().length === 0) {
			enqueueAccountId = activeAccount;
		}
	});

	onDestroy(() => {
		downloadsStore.closeDrawer();
	});

	function formatHour(hour: number): string {
		const clamped = Math.max(0, Math.min(23, Math.trunc(Number.isFinite(hour) ? hour : 0)));
		return `${String(clamped).padStart(2, '0')}:00`;
	}

	function parsePositiveInt(raw: string): number | null {
		const trimmed = raw.trim();
		if (!/^\d+$/.test(trimmed)) {
			return null;
		}
		const parsed = Number.parseInt(trimmed, 10);
		return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null;
	}

	function handleWindowKeydown(event: KeyboardEvent): void {
		if (event.key === 'Escape' && downloadsStore.drawerOpen) {
			event.preventDefault();
			downloadsStore.closeDrawer();
		}
	}

	function canPause(status: QueueStatus): boolean {
		return status === 'active' || status === 'pending' || status === 'scheduled_night';
	}

	function canResume(status: QueueStatus): boolean {
		return status === 'paused' || status === 'scheduled_night';
	}

	function canPrioritize(status: QueueStatus): boolean {
		return status === 'pending' || status === 'scheduled_night' || status === 'paused';
	}

	function isItemBusy(item: QueueItemTelemetryDto): boolean {
		const action = downloadsStore.busyAction;
		if (!action) {
			return false;
		}
		return (
			action.startsWith(`item:${item.lecture_id}:`) ||
			action === `transcode:${item.lecture_id}`
		);
	}

	async function handleEnqueueSubmit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		enqueueValidationError = null;

		const courseId = parsePositiveInt(enqueueCourseId);
		if (courseId === null) {
			enqueueValidationError = 'Enter a positive numeric Course ID.';
			return;
		}

		const resolvedAccountId = (enqueueAccountId.trim() || accountsStore.activeAccountId || '').trim();
		if (!resolvedAccountId) {
			enqueueValidationError = 'Connect or specify an Account ID before enqueuing.';
			return;
		}

		const trimmedRange = enqueueSectionRange.trim();
		if (!trimmedRange) {
			enqueueValidationError = 'Enter a section range (for example, "1, 3-5").';
			return;
		}

		const request: DownloadRequestDto = {
			course_id: courseId,
			account_id: resolvedAccountId,
			section_range: trimmedRange,
			target_resolution: enqueueResolution,
			include_subtitles: enqueueSubtitles,
			include_attachments: enqueueAttachments,
			compress_hevc: enqueueHevc,
			schedule_night: enqueueNight
		};

		const enqueued = await downloadsStore.enqueue(request);
		if (enqueued) {
			enqueueSectionRange = '';
		}
	}

	async function handleSaveSettings(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		storageValidationError = null;

		const bandwidth = Math.max(0, Math.trunc(Number(draftBandwidthKbps) || 0));
		const maxConcurrent = Math.trunc(Number(draftMaxConcurrent) || 1);
		const startHour = Math.trunc(Number(draftNightStartHour));
		const endHour = Math.trunc(Number(draftNightEndHour));

		if (maxConcurrent < 1 || maxConcurrent > 6) {
			storageValidationError = 'Max concurrent downloads must be between 1 and 6.';
			return;
		}
		if (!Number.isInteger(startHour) || startHour < 0 || startHour > 23) {
			storageValidationError = 'Night window start hour must be between 0 and 23.';
			return;
		}
		if (!Number.isInteger(endHour) || endHour < 0 || endHour > 23) {
			storageValidationError = 'Night window end hour must be between 0 and 23.';
			return;
		}

		const payload: DownloaderSettingsDto = {
			max_bandwidth_kbps: bandwidth,
			night_window_enabled: draftNightEnabled,
			night_start_hour: startHour,
			night_end_hour: endHour,
			pause_on_metered: draftPauseOnMetered,
			archive_dir: draftArchiveDir.trim(),
			max_concurrent: maxConcurrent
		};

		await downloadsStore.saveSettings(payload);
	}

	async function handleRelocateArchive(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		storageValidationError = null;

		const trimmed = relocatePath.trim();
		if (!trimmed) {
			storageValidationError = 'Enter a destination archive directory path.';
			return;
		}

		const report = await downloadsStore.relocateArchive(trimmed);
		if (report) {
			relocatePath = '';
		}
	}

	async function handleAuditMissing(): Promise<void> {
		storageValidationError = null;
		const trimmedCourse = auditCourseId.trim();
		if (!trimmedCourse) {
			await downloadsStore.runMissingFilesAudit();
			return;
		}
		const courseId = parsePositiveInt(trimmedCourse);
		if (courseId === null) {
			storageValidationError = 'Audit Course ID filter must be a positive integer or blank.';
			return;
		}
		await downloadsStore.runMissingFilesAudit(courseId);
	}

	async function handleVaultToggle(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		vaultValidationError = null;

		const courseId = parsePositiveInt(vaultCourseId);
		if (courseId === null) {
			vaultValidationError = 'Enter a positive numeric Course ID.';
			return;
		}
		if (vaultPassphrase.length < MIN_VAULT_PASSPHRASE_LEN) {
			vaultValidationError = `Passphrase must be at least ${MIN_VAULT_PASSPHRASE_LEN} characters.`;
			return;
		}

		const report = await downloadsStore.toggleVault(courseId, vaultPassphrase);
		if (report) {
			vaultPassphrase = '';
		}
	}
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#if downloadsStore.drawerOpen}
	<div
		class="fixed inset-0 z-50 flex justify-end bg-black/55 backdrop-blur-[1px]"
		role="presentation"
		onclick={(event) => {
			if (event.target === event.currentTarget) {
				downloadsStore.closeDrawer();
			}
		}}
	>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="downloads-drawer-title"
			class="flex h-full w-full max-w-[540px] flex-col border-l border-[var(--border-strong)] bg-[#202020] text-[var(--text-primary)] shadow-2xl"
		>
			<header class="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--border-subtle)] bg-[#292929] px-4 py-3">
				<div class="flex min-w-0 items-center gap-2.5">
					<span class="flex h-7 w-7 shrink-0 items-center justify-center rounded-[6px] bg-[var(--accent-subtle)] text-[var(--accent-primary)]">
						<Download class="h-4 w-4" />
					</span>
					<div class="min-w-0">
						<h2 id="downloads-drawer-title" class="truncate text-sm font-semibold text-[var(--text-primary)]">
							Offline Downloads &amp; Vault
						</h2>
						<p class="truncate text-[11px] text-[var(--text-secondary)]">
							Live queue telemetry, storage management, and AES-256-GCM vault
						</p>
					</div>
				</div>

				<div class="flex shrink-0 items-center gap-1.5">
					{#if downloadsStore.hasPausableItems || downloadsStore.hasResumableItems}
						<button
							type="button"
							disabled={isBusy}
							onclick={() => void downloadsStore.togglePauseAll()}
							class="inline-flex h-7 items-center gap-1.5 rounded-[6px] border border-[var(--border-subtle)] bg-[#2C2C2C] px-2.5 text-xs font-medium text-[var(--text-primary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] disabled:opacity-50"
						>
							{#if downloadsStore.hasPausableItems}
								<Pause class="h-3.5 w-3.5 text-[var(--status-warning)]" />
								<span>Pause All</span>
							{:else}
								<Play class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
								<span>Resume All</span>
							{/if}
						</button>
					{/if}

					<button
						type="button"
						onclick={() => downloadsStore.closeDrawer()}
						aria-label="Close downloads drawer"
						class="rounded-[6px] p-1.5 text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
					>
						<X class="h-4 w-4" />
					</button>
				</div>
			</header>

			<div class="shrink-0 border-b border-[var(--border-subtle)] bg-[#292929]/75 px-4 py-2.5">
				<div class="grid grid-cols-3 gap-2">
					<div class="rounded-[6px] border border-[var(--border-subtle)] bg-[#2C2C2C] px-2.5 py-1.5">
						<span class="block text-[10px] tracking-wide text-[var(--text-muted)] uppercase">Active</span>
						<span class="text-sm font-semibold tabular-nums text-[var(--accent-primary)]">
							{telemetry.active_count}
						</span>
					</div>
					<div class="rounded-[6px] border border-[var(--border-subtle)] bg-[#2C2C2C] px-2.5 py-1.5">
						<span class="block text-[10px] tracking-wide text-[var(--text-muted)] uppercase">Pending</span>
						<span class="text-sm font-semibold tabular-nums text-[var(--text-primary)]">
							{telemetry.pending_count}
						</span>
					</div>
					<div class="rounded-[6px] border border-[var(--border-subtle)] bg-[#2C2C2C] px-2.5 py-1.5">
						<span class="block text-[10px] tracking-wide text-[var(--text-muted)] uppercase">Throughput</span>
						<span class="text-sm font-semibold tabular-nums text-[var(--text-primary)]">
							{formatSpeedKbps(telemetry.total_speed_kbps)}
						</span>
					</div>
				</div>

				<div class="mt-2 flex flex-wrap items-center gap-2 text-[11px]">
					{#if telemetry.paused_for_metered}
						<span
							role="status"
							class="inline-flex items-center gap-1.5 rounded-[5px] border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] px-2 py-0.5 font-medium text-[var(--status-warning)]"
						>
							<WifiOff class="h-3 w-3 shrink-0" />
							<span>Metered Network Pause</span>
						</span>
					{:else}
						<span class="inline-flex items-center gap-1.5 rounded-[5px] border border-[var(--border-subtle)] bg-[#2C2C2C] px-2 py-0.5 text-[var(--text-secondary)]">
							<Wifi class="h-3 w-3 shrink-0 text-[var(--status-success)]" />
							<span>Network Ready</span>
						</span>
					{/if}

					<span
						class="inline-flex items-center gap-1.5 rounded-[5px] border px-2 py-0.5 {telemetry.night_window_open
							? 'border-[#6CCB5F]/35 bg-[#6CCB5F]/12 text-[var(--status-success)]'
							: 'border-[var(--border-subtle)] bg-[#2C2C2C] text-[var(--text-secondary)]'}"
					>
						<Moon class="h-3 w-3 shrink-0" />
						<span>
							Night Window ({nightWindowRangeLabel}):
							<strong>{telemetry.night_window_open ? 'Open' : 'Closed'}</strong>
						</span>
					</span>
				</div>
			</div>

			{#if downloadsStore.isDrmError && downloadsStore.errorMessage}
				<div
					role="alert"
					class="flex shrink-0 items-start justify-between gap-3 border-b border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] px-4 py-2.5 text-xs"
				>
					<div class="flex min-w-0 items-start gap-2">
						<ShieldAlert class="mt-0.5 h-4 w-4 shrink-0 text-[var(--status-warning)]" />
						<div class="min-w-0 space-y-0.5">
							<div class="flex flex-wrap items-center gap-1.5">
								<p class="font-semibold text-[var(--status-warning)]">
									DRM-Protected Content (Live Playback Only)
								</p>
								<span class="rounded bg-black/30 px-1.5 py-0.5 font-mono text-[10px] text-[var(--status-warning)]">
									DRM_PROTECTED_LIVE_ONLY
								</span>
							</div>
							<p class="break-words text-[var(--text-primary)]">{downloadsStore.errorMessage}</p>
						</div>
					</div>
					<button
						type="button"
						onclick={() => downloadsStore.dismissError()}
						aria-label="Dismiss DRM warning"
						class="shrink-0 rounded p-1 text-[var(--text-secondary)] hover:bg-white/10 hover:text-[var(--text-primary)]"
					>
						<X class="h-3.5 w-3.5" />
					</button>
				</div>
			{:else if downloadsStore.errorMessage}
				<div
					role="alert"
					class="flex shrink-0 items-start justify-between gap-3 border-b border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-4 py-2.5 text-xs"
				>
					<div class="flex min-w-0 items-start gap-2">
						<TriangleAlert class="mt-0.5 h-4 w-4 shrink-0 text-[var(--status-danger)]" />
						<p class="min-w-0 break-words text-[var(--text-primary)]">
							{downloadsStore.errorMessage}
						</p>
					</div>
					<button
						type="button"
						onclick={() => downloadsStore.dismissError()}
						aria-label="Dismiss error"
						class="shrink-0 rounded p-1 text-[var(--text-secondary)] hover:bg-white/10 hover:text-[var(--text-primary)]"
					>
						<X class="h-3.5 w-3.5" />
					</button>
				</div>
			{/if}

			{#if downloadsStore.statusMessage}
				<div
					role="status"
					aria-live="polite"
					class="flex shrink-0 items-center justify-between gap-2 border-b border-[#6CCB5F]/30 bg-[#6CCB5F]/10 px-4 py-2 text-xs text-[var(--text-primary)]"
				>
					<div class="flex min-w-0 items-center gap-2">
						<Check class="h-3.5 w-3.5 shrink-0 text-[var(--status-success)]" />
						<span class="truncate">{downloadsStore.statusMessage}</span>
					</div>
					<button
						type="button"
						onclick={() => downloadsStore.dismissStatus()}
						aria-label="Dismiss status message"
						class="shrink-0 rounded p-0.5 text-[var(--text-secondary)] hover:bg-white/10 hover:text-[var(--text-primary)]"
					>
						<X class="h-3.5 w-3.5" />
					</button>
				</div>
			{/if}

			<div
				role="tablist"
				aria-label="Downloads drawer sections"
				class="grid shrink-0 grid-cols-3 gap-1 border-b border-[var(--border-subtle)] bg-[#292929]/50 px-4 py-2"
			>
				<button
					type="button"
					role="tab"
					aria-selected={activeTab === 'queue'}
					onclick={() => {
						activeTab = 'queue';
					}}
					class="flex h-7 items-center justify-center gap-1.5 rounded-[6px] border text-xs font-medium transition-colors {activeTab === 'queue'
						? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)] text-[var(--text-primary)]'
						: 'border-transparent text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
				>
					<Download class="h-3.5 w-3.5" />
					<span>Queue</span>
					{#if telemetry.items.length > 0}
						<span class="rounded-full bg-white/10 px-1.5 py-0.5 text-[10px] leading-none tabular-nums">
							{telemetry.items.length}
						</span>
					{/if}
				</button>

				<button
					type="button"
					role="tab"
					aria-selected={activeTab === 'settings'}
					onclick={() => {
						activeTab = 'settings';
					}}
					class="flex h-7 items-center justify-center gap-1.5 rounded-[6px] border text-xs font-medium transition-colors {activeTab === 'settings'
						? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)] text-[var(--text-primary)]'
						: 'border-transparent text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
				>
					<Settings class="h-3.5 w-3.5" />
					<span>Settings &amp; Storage</span>
				</button>

				<button
					type="button"
					role="tab"
					aria-selected={activeTab === 'vault'}
					onclick={() => {
						activeTab = 'vault';
					}}
					class="flex h-7 items-center justify-center gap-1.5 rounded-[6px] border text-xs font-medium transition-colors {activeTab === 'vault'
						? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)] text-[var(--text-primary)]'
						: 'border-transparent text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
				>
					<Lock class="h-3.5 w-3.5" />
					<span>Course Vault</span>
				</button>
			</div>

			<div class="min-h-0 flex-1 space-y-4 overflow-y-auto p-4">
				{#if activeTab === 'queue'}
					<section aria-label="Download queue items" class="space-y-2.5">
						<div class="flex items-center justify-between">
							<h3 class="text-xs font-semibold tracking-wide text-[var(--text-secondary)] uppercase">
								Live Queue ({telemetry.items.length})
							</h3>
							{#if downloadsStore.lastTranscodeResult}
								{@const tx = downloadsStore.lastTranscodeResult}
								<span class="rounded-[5px] border border-[var(--border-subtle)] bg-[#2C2C2C] px-2 py-0.5 text-[10px] text-[var(--text-secondary)]">
									HEVC #{tx.lecture_id}: {tx.encoder_used} · {formatByteSize(tx.original_bytes)} → {formatByteSize(tx.transcoded_bytes)}
								</span>
							{/if}
						</div>

						{#if telemetry.items.length === 0}
							<div class="rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C]/60 px-4 py-7 text-center">
								<Download class="mx-auto h-5 w-5 text-[var(--text-muted)]" />
								<p class="mt-2 text-xs font-medium text-[var(--text-primary)]">
									No downloads queued
								</p>
								<p class="mt-1 text-[11px] text-[var(--text-secondary)]">
									Use Quick Section Range Enqueue below to queue offline course videos.
								</p>
							</div>
						{:else}
							<ul class="space-y-2">
								{#each telemetry.items as item (item.queue_id)}
									{@const statusMeta = QUEUE_STATUS_META[item.status]}
									{@const itemBusy = isItemBusy(item)}
									<li class="rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C] p-3">
										<div class="flex items-start justify-between gap-2">
											<div class="min-w-0 flex-1">
												<div class="flex items-center gap-1.5">
													<span class="truncate text-xs font-medium text-[var(--text-primary)]" title={item.lecture_title}>
														{item.lecture_title}
													</span>
												</div>
												<div class="mt-1 flex flex-wrap items-center gap-2 text-[11px] text-[var(--text-secondary)]">
													<span class="font-mono text-[10px] text-[var(--text-muted)]">
														C#{item.course_id} · L#{item.lecture_id}
													</span>
													<span>{item.target_resolution}p</span>
													<span class="tabular-nums">{formatByteSize(item.bytes_downloaded)}</span>
													{#if item.status === 'active' || item.speed_kbps > 0}
														<span class="tabular-nums text-[var(--accent-primary)]">
															{formatSpeedKbps(item.speed_kbps)}
														</span>
													{/if}
													{#if item.retry_count > 0}
														<span class="text-[var(--status-warning)]">
															Retries: {item.retry_count}
														</span>
													{/if}
												</div>
											</div>

											<span
												class="shrink-0 rounded-[5px] border px-2 py-0.5 text-[10px] font-medium {statusMeta.badgeClass}"
											>
												{statusMeta.label}
											</span>
										</div>

										{#if item.last_error}
											<div
												title={item.last_error}
												class="mt-2 flex items-start gap-1.5 rounded-[5px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-2 py-1 text-[11px] text-[var(--status-danger)]"
											>
												<TriangleAlert class="mt-0.5 h-3 w-3 shrink-0" />
												<span class="line-clamp-2 break-words">{item.last_error}</span>
											</div>
										{/if}

										<div class="mt-2.5 flex flex-wrap items-center justify-end gap-1.5 border-t border-[var(--border-subtle)] pt-2">
											{#if canPause(item.status)}
												<button
													type="button"
													disabled={itemBusy}
													onclick={() => void downloadsStore.controlItem(item.lecture_id, 'pause')}
													title="Pause download"
													class="inline-flex h-6 items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-[#202020] px-2 text-[11px] text-[var(--text-primary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] disabled:opacity-45"
												>
													<Pause class="h-3 w-3" />
													<span>Pause</span>
												</button>
											{/if}

											{#if canResume(item.status)}
												<button
													type="button"
													disabled={itemBusy}
													onclick={() => void downloadsStore.controlItem(item.lecture_id, 'resume')}
													title="Resume download"
													class="inline-flex h-6 items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-[#202020] px-2 text-[11px] text-[var(--text-primary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] disabled:opacity-45"
												>
													<Play class="h-3 w-3 text-[var(--accent-primary)]" />
													<span>Resume</span>
												</button>
											{/if}

											{#if item.status === 'failed'}
												<button
													type="button"
													disabled={itemBusy}
													onclick={() => void downloadsStore.controlItem(item.lecture_id, 'retry')}
													title="Retry download"
													class="inline-flex h-6 items-center gap-1 rounded-[5px] border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] px-2 text-[11px] text-[var(--status-warning)] transition-colors hover:bg-[var(--status-warning)]/20 disabled:opacity-45"
												>
													<RotateCcw class="h-3 w-3" />
													<span>Retry</span>
												</button>
											{/if}

											{#if canPrioritize(item.status)}
												<button
													type="button"
													disabled={itemBusy}
													onclick={() => void downloadsStore.controlItem(item.lecture_id, 'prioritize')}
													title="Boost queue priority"
													class="inline-flex h-6 items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-[#202020] px-2 text-[11px] text-[var(--text-primary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] disabled:opacity-45"
												>
													<ArrowUp class="h-3 w-3" />
													<span>Prioritize</span>
												</button>
											{/if}

											{#if item.status === 'completed'}
												<button
													type="button"
													disabled={itemBusy}
													onclick={() => void downloadsStore.transcodeHevc(item.lecture_id)}
													title="Compress offline video to H.265 (HEVC)"
													class="inline-flex h-6 items-center gap-1 rounded-[5px] border border-[var(--accent-primary)]/35 bg-[var(--accent-subtle)] px-2 text-[11px] font-medium text-[var(--accent-primary)] transition-colors hover:bg-[var(--accent-primary)]/20 disabled:opacity-45"
												>
													{#if downloadsStore.busyAction === `transcode:${item.lecture_id}`}
														<RefreshCw class="h-3 w-3 animate-spin" />
														<span>Transcoding...</span>
													{:else}
														<Film class="h-3 w-3" />
														<span>H.265 Transcode</span>
													{/if}
												</button>
											{/if}

											<button
												type="button"
												disabled={itemBusy}
												onclick={() => void downloadsStore.controlItem(item.lecture_id, 'cancel')}
												title="Remove from queue"
												class="inline-flex h-6 items-center gap-1 rounded-[5px] border border-transparent px-2 text-[11px] text-[var(--text-secondary)] transition-colors hover:border-[var(--status-danger-border)] hover:bg-[var(--status-danger-bg)] hover:text-[var(--status-danger)] disabled:opacity-45"
											>
												<Trash2 class="h-3 w-3" />
												<span>Cancel</span>
											</button>
										</div>
									</li>
								{/each}
							</ul>
						{/if}
					</section>

					<section
						aria-label="Quick section range enqueue"
						class="rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C] p-3.5"
					>
						<h3 class="text-xs font-semibold text-[var(--text-primary)]">
							Quick Section Range Enqueue
						</h3>
						<p class="mt-0.5 text-[11px] text-[var(--text-secondary)]">
							Queue specific course sections (pruned sections are skipped automatically; DRM
							content is rejected for live playback only).
						</p>

						<form onsubmit={(event) => void handleEnqueueSubmit(event)} class="mt-3 space-y-3">
							<div class="grid grid-cols-2 gap-2.5">
								<div class="space-y-1">
									<label for="enqueue-course-id" class="block text-[11px] font-medium text-[var(--text-secondary)]">
										Course ID
									</label>
									<input
										id="enqueue-course-id"
										type="number"
										min="1"
										step="1"
										bind:value={enqueueCourseId}
										placeholder="e.g. 1565838"
										class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
									/>
								</div>

								<div class="space-y-1">
									<label for="enqueue-section-range" class="block text-[11px] font-medium text-[var(--text-secondary)]">
										Section range
									</label>
									<input
										id="enqueue-section-range"
										type="text"
										bind:value={enqueueSectionRange}
										placeholder="1, 3-5"
										autocomplete="off"
										class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
									/>
								</div>
							</div>

							<div class="grid grid-cols-2 gap-2.5">
								<div class="space-y-1">
									<label for="enqueue-account-id" class="block text-[11px] font-medium text-[var(--text-secondary)]">
										Account ID
									</label>
									<input
										id="enqueue-account-id"
										type="text"
										bind:value={enqueueAccountId}
										placeholder={accountsStore.activeAccountId ?? 'Active account ID'}
										autocomplete="off"
										class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 font-mono text-[11px] text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
									/>
								</div>

								<div class="space-y-1">
									<label for="enqueue-resolution" class="block text-[11px] font-medium text-[var(--text-secondary)]">
										Target resolution
									</label>
									<select
										id="enqueue-resolution"
										bind:value={enqueueResolution}
										class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2 text-xs text-[var(--text-primary)] focus:border-[var(--accent-primary)] focus:outline-none"
									>
										<option value={1080}>1080p (Full HD)</option>
										<option value={720}>720p (HD)</option>
									</select>
								</div>
							</div>

							<div class="grid grid-cols-2 gap-2 pt-0.5 text-xs text-[var(--text-primary)]">
								<label class="flex cursor-pointer items-center gap-2">
									<input
										type="checkbox"
										bind:checked={enqueueSubtitles}
										class="h-3.5 w-3.5 accent-[var(--accent-primary)]"
									/>
									<span>Subtitles (.vtt)</span>
								</label>
								<label class="flex cursor-pointer items-center gap-2">
									<input
										type="checkbox"
										bind:checked={enqueueAttachments}
										class="h-3.5 w-3.5 accent-[var(--accent-primary)]"
									/>
									<span>Attachments</span>
								</label>
								<label class="flex cursor-pointer items-center gap-2">
									<input
										type="checkbox"
										bind:checked={enqueueHevc}
										class="h-3.5 w-3.5 accent-[var(--accent-primary)]"
									/>
									<span>Compress H.265 (HEVC)</span>
								</label>
								<label class="flex cursor-pointer items-center gap-2">
									<input
										type="checkbox"
										bind:checked={enqueueNight}
										class="h-3.5 w-3.5 accent-[var(--accent-primary)]"
									/>
									<span>Schedule night window</span>
								</label>
							</div>

							{#if enqueueValidationError}
								<p class="text-[11px] text-[var(--status-danger)]">{enqueueValidationError}</p>
							{/if}

							<div class="flex justify-end">
								<button
									type="submit"
									disabled={downloadsStore.busyAction === 'enqueue'}
									class="fluent-btn-accent inline-flex h-8 items-center gap-1.5 rounded-[6px] px-3 text-xs font-semibold transition-colors disabled:opacity-50"
								>
									<Download class="h-3.5 w-3.5" />
									<span>
										{downloadsStore.busyAction === 'enqueue' ? 'Enqueuing...' : 'Enqueue Sections'}
									</span>
								</button>
							</div>
						</form>
					</section>
				{:else if activeTab === 'settings'}
					<section
						aria-label="Downloader configuration"
						class="rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C] p-3.5"
					>
						<h3 class="text-xs font-semibold text-[var(--text-primary)]">
							Bandwidth, Scheduler &amp; Network Policy
						</h3>

						<form onsubmit={(event) => void handleSaveSettings(event)} class="mt-3 space-y-3">
							<div class="grid grid-cols-2 gap-2.5">
								<div class="space-y-1">
									<label for="dl-bandwidth-cap" class="block text-[11px] font-medium text-[var(--text-secondary)]">
										Bandwidth cap (KB/s, 0 = unlimited)
									</label>
									<input
										id="dl-bandwidth-cap"
										type="number"
										min="0"
										step="100"
										bind:value={draftBandwidthKbps}
										class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 text-xs text-[var(--text-primary)] focus:border-[var(--accent-primary)] focus:outline-none"
									/>
								</div>

								<div class="space-y-1">
									<label for="dl-max-concurrent" class="block text-[11px] font-medium text-[var(--text-secondary)]">
										Max concurrent (1–6)
									</label>
									<input
										id="dl-max-concurrent"
										type="number"
										min="1"
										max="6"
										step="1"
										bind:value={draftMaxConcurrent}
										class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 text-xs text-[var(--text-primary)] focus:border-[var(--accent-primary)] focus:outline-none"
									/>
								</div>
							</div>

							<div class="space-y-2 rounded-[6px] border border-[var(--border-subtle)] bg-[#202020]/70 p-2.5">
								<label class="flex cursor-pointer items-center justify-between gap-2 text-xs">
									<span class="flex items-center gap-2 font-medium text-[var(--text-primary)]">
										<Moon class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
										<span>Night Window ({draftNightWindowLabel})</span>
									</span>
									<input
										type="checkbox"
										bind:checked={draftNightEnabled}
										class="h-3.5 w-3.5 accent-[var(--accent-primary)]"
									/>
								</label>

								<div class="grid grid-cols-2 gap-2.5 pt-1">
									<div class="space-y-1">
										<label for="dl-night-start" class="block text-[11px] text-[var(--text-secondary)]">
											Start hour (0–23)
										</label>
										<input
											id="dl-night-start"
											type="number"
											min="0"
											max="23"
											step="1"
											bind:value={draftNightStartHour}
											class="h-7 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2 text-xs text-[var(--text-primary)] focus:border-[var(--accent-primary)] focus:outline-none"
										/>
									</div>
									<div class="space-y-1">
										<label for="dl-night-end" class="block text-[11px] text-[var(--text-secondary)]">
											End hour (0–23)
										</label>
										<input
											id="dl-night-end"
											type="number"
											min="0"
											max="23"
											step="1"
											bind:value={draftNightEndHour}
											class="h-7 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2 text-xs text-[var(--text-primary)] focus:border-[var(--accent-primary)] focus:outline-none"
										/>
									</div>
								</div>
							</div>

							<label class="flex cursor-pointer items-center justify-between gap-2 rounded-[6px] border border-[var(--border-subtle)] bg-[#202020]/70 px-2.5 py-2 text-xs">
								<span class="flex items-center gap-2 text-[var(--text-primary)]">
									<WifiOff class="h-3.5 w-3.5 text-[var(--status-warning)]" />
									<span>Pause downloads on metered Windows networks</span>
								</span>
								<input
									type="checkbox"
									bind:checked={draftPauseOnMetered}
									class="h-3.5 w-3.5 accent-[var(--accent-primary)]"
								/>
							</label>

							<div class="flex justify-end">
								<button
									type="submit"
									disabled={downloadsStore.busyAction === 'settings'}
									class="fluent-btn-accent inline-flex h-8 items-center gap-1.5 rounded-[6px] px-3 text-xs font-semibold transition-colors disabled:opacity-50"
								>
									<Check class="h-3.5 w-3.5" />
									<span>
										{downloadsStore.busyAction === 'settings' ? 'Saving...' : 'Save Settings'}
									</span>
								</button>
							</div>
						</form>
					</section>

					<section
						aria-label="Archive storage and audit"
						class="space-y-3 rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C] p-3.5"
					>
						<div class="flex items-center gap-2">
							<HardDrive class="h-4 w-4 text-[var(--accent-primary)]" />
							<h3 class="text-xs font-semibold text-[var(--text-primary)]">
								Offline Archive Directory
							</h3>
						</div>

						<div class="rounded-[6px] border border-[var(--border-subtle)] bg-[#202020] px-2.5 py-2">
							<span class="block text-[10px] tracking-wide text-[var(--text-muted)] uppercase">
								Current archive path
							</span>
							<p class="mt-0.5 break-all font-mono text-[11px] text-[var(--text-primary)]">
								{settings?.archive_dir || 'Not loaded'}
							</p>
						</div>

						<form onsubmit={(event) => void handleRelocateArchive(event)} class="space-y-2">
							<label for="relocate-archive-input" class="block text-[11px] font-medium text-[var(--text-secondary)]">
								Relocate archive directory
							</label>
							<div class="flex gap-2">
								<input
									id="relocate-archive-input"
									type="text"
									bind:value={relocatePath}
									placeholder="Enter destination folder path"
									autocomplete="off"
									class="h-8 min-w-0 flex-1 rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 font-mono text-[11px] text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
								/>
								<button
									type="submit"
									disabled={downloadsStore.busyAction === 'relocate'}
									class="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-3 text-xs font-medium text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-hover)] disabled:opacity-50"
								>
									<Folder class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
									<span>{downloadsStore.busyAction === 'relocate' ? 'Moving...' : 'Relocate'}</span>
								</button>
							</div>
						</form>

						{#if downloadsStore.lastRelocateReport}
							{@const reloc = downloadsStore.lastRelocateReport}
							<div class="rounded-[6px] border border-[var(--border-subtle)] bg-[#202020]/80 p-2.5 text-[11px] text-[var(--text-secondary)]">
								<p class="font-medium text-[var(--text-primary)]">Last Relocation Summary</p>
								<p class="mt-1">
									Moved <strong class="text-[var(--text-primary)]">{reloc.files_moved}</strong> files ·
									Updated <strong class="text-[var(--text-primary)]">{reloc.courses_updated}</strong> courses &amp;
									<strong class="text-[var(--text-primary)]">{reloc.lectures_updated}</strong> lectures
								</p>
								<p class="mt-0.5 break-all font-mono text-[10px] text-[var(--text-muted)]">
									{reloc.old_dir} → {reloc.new_dir}
								</p>
							</div>
						{/if}

						<div class="border-t border-[var(--border-subtle)] pt-3">
							<div class="flex items-end gap-2">
								<div class="min-w-0 flex-1 space-y-1">
									<label for="audit-course-id" class="block text-[11px] font-medium text-[var(--text-secondary)]">
										Audit missing files (optional Course ID)
									</label>
									<input
										id="audit-course-id"
										type="number"
										min="1"
										step="1"
										bind:value={auditCourseId}
										placeholder="All courses"
										class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
									/>
								</div>
								<button
									type="button"
									disabled={downloadsStore.busyAction === 'audit'}
									onclick={() => void handleAuditMissing()}
									class="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-3 text-xs font-medium text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-hover)] disabled:opacity-50"
								>
									<RefreshCw
										class="h-3.5 w-3.5 text-[var(--accent-primary)] {downloadsStore.busyAction === 'audit'
											? 'animate-spin'
											: ''}"
									/>
									<span>Audit Missing Files</span>
								</button>
							</div>

							{#if downloadsStore.auditReport}
								{@const audit = downloadsStore.auditReport}
								<div class="mt-2.5 grid grid-cols-3 gap-2 rounded-[6px] border border-[var(--border-subtle)] bg-[#202020]/80 p-2.5 text-center">
									<div>
										<span class="block text-[10px] text-[var(--text-muted)] uppercase">Checked</span>
										<span class="text-xs font-semibold tabular-nums text-[var(--text-primary)]">
											{audit.checked_lectures}
										</span>
									</div>
									<div>
										<span class="block text-[10px] text-[var(--text-muted)] uppercase">Missing</span>
										<span class="text-xs font-semibold tabular-nums {audit.missing_lecture_ids.length > 0
											? 'text-[var(--status-danger)]'
											: 'text-[var(--text-primary)]'}">
											{audit.missing_lecture_ids.length}
										</span>
									</div>
									<div>
										<span class="block text-[10px] text-[var(--text-muted)] uppercase">Recovered</span>
										<span class="text-xs font-semibold tabular-nums {audit.recovered_lecture_ids.length > 0
											? 'text-[var(--status-success)]'
											: 'text-[var(--text-primary)]'}">
											{audit.recovered_lecture_ids.length}
										</span>
									</div>
								</div>
							{/if}
						</div>

						{#if storageValidationError}
							<p class="text-[11px] text-[var(--status-danger)]">{storageValidationError}</p>
						{/if}
					</section>
				{:else}
					<section
						aria-label="Course vault encryption"
						class="space-y-3 rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C] p-3.5"
					>
						<div class="flex items-start gap-2.5">
							<span class="flex h-7 w-7 shrink-0 items-center justify-center rounded-[6px] bg-[var(--accent-subtle)] text-[var(--accent-primary)]">
								<ShieldCheck class="h-4 w-4" />
							</span>
							<div>
								<h3 class="text-xs font-semibold text-[var(--text-primary)]">
									Course Vault (AES-256-GCM)
								</h3>
								<p class="mt-0.5 text-[11px] leading-relaxed text-[var(--text-secondary)]">
									Encrypt or decrypt all offline video files for a course using streaming
									AES-256-GCM with an Argon2-derived key. Passphrase verifiers are stored in
									Windows Credential Manager.
								</p>
							</div>
						</div>

						<form onsubmit={(event) => void handleVaultToggle(event)} class="space-y-3">
							<div class="space-y-1">
								<label for="vault-course-id" class="block text-[11px] font-medium text-[var(--text-secondary)]">
									Course ID
								</label>
								<input
									id="vault-course-id"
									type="number"
									min="1"
									step="1"
									bind:value={vaultCourseId}
									placeholder="e.g. 1565838"
									class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
								/>
							</div>

							<div class="space-y-1">
								<div class="flex items-center justify-between">
									<label for="vault-passphrase" class="block text-[11px] font-medium text-[var(--text-secondary)]">
										Vault passphrase (minimum {MIN_VAULT_PASSPHRASE_LEN} characters)
									</label>
									<span
										class="text-[10px] tabular-nums {vaultPassphrase.length >= MIN_VAULT_PASSPHRASE_LEN
											? 'text-[var(--status-success)]'
											: 'text-[var(--text-muted)]'}"
									>
										{vaultPassphrase.length}/{MIN_VAULT_PASSPHRASE_LEN}+
									</span>
								</div>
								<input
									id="vault-passphrase"
									type="password"
									bind:value={vaultPassphrase}
									minlength={MIN_VAULT_PASSPHRASE_LEN}
									placeholder="Enter course vault passphrase"
									autocomplete="off"
									class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
								/>
							</div>

							{#if vaultValidationError}
								<p class="text-[11px] text-[var(--status-danger)]">{vaultValidationError}</p>
							{/if}

							<div class="flex justify-end">
								<button
									type="submit"
									disabled={downloadsStore.busyAction === 'vault'}
									class="fluent-btn-accent inline-flex h-8 items-center gap-1.5 rounded-[6px] px-3 text-xs font-semibold transition-colors disabled:opacity-50"
								>
									{#if downloadsStore.busyAction === 'vault'}
										<RefreshCw class="h-3.5 w-3.5 animate-spin" />
										<span>Processing Vault...</span>
									{:else}
										<Lock class="h-3.5 w-3.5" />
										<span>Encrypt / Decrypt Vault</span>
									{/if}
								</button>
							</div>
						</form>

						{#if downloadsStore.lastVaultReport}
							{@const report = downloadsStore.lastVaultReport}
							<div class="rounded-[6px] border border-[var(--border-subtle)] bg-[#202020]/85 p-3 text-xs">
								<div class="flex items-center justify-between gap-2">
									<span class="font-medium text-[var(--text-primary)]">
										Course #{report.course_id} Vault
									</span>
									<span
										class="inline-flex items-center gap-1 rounded-[5px] border px-2 py-0.5 text-[10px] font-medium {report.encrypted
											? 'border-[var(--accent-primary)]/40 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
											: 'border-[#6CCB5F]/35 bg-[#6CCB5F]/12 text-[var(--status-success)]'}"
									>
										{#if report.encrypted}
											<Lock class="h-3 w-3" />
											<span>Encrypted</span>
										{:else}
											<LockOpen class="h-3 w-3" />
											<span>Decrypted</span>
										{/if}
									</span>
								</div>
								<p class="mt-1.5 text-[11px] text-[var(--text-secondary)]">
									Files processed: <strong class="text-[var(--text-primary)]">{report.files_processed}</strong>
								</p>
							</div>
						{/if}
					</section>
				{/if}
			</div>
		</div>
	</div>
{/if}
