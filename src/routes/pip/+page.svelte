<script lang="ts">
	import { convertFileSrc, isTauri } from '@tauri-apps/api/core';
	import { emitTo, type UnlistenFn } from '@tauri-apps/api/event';
	import { getCurrentWebview } from '@tauri-apps/api/webview';
	import {
		Lock,
		LockOpen,
		MonitorPlay,
		Pause,
		Play,
		RotateCcw,
		RotateCw,
		ShieldCheck,
		X
	} from 'lucide-svelte';
	import {
		PIP_HOVER_EVENT,
		PIP_READY_EVENT,
		PIP_SYNC_EVENT,
		PLAYER_CONTROL_EVENT,
		playerControl,
		togglePipMode
	} from '../../lib/ipc';
	import type {
		MountedLectureDto,
		PipHoverPayload,
		PipPlaybackSnapshot,
		PlayerAction
	} from '../../lib/types';

	const DEFAULT_CLICK_THROUGH_OPACITY = 0.4;
	const VIDEO_SYNC_DRIFT_SEC = 0.75;

	let interactive = $state(false);
	let opacity = $state(DEFAULT_CLICK_THROUGH_OPACITY);
	let mounted = $state<MountedLectureDto | null>(null);
	let isPlaying = $state(false);
	let currentTimeSec = $state(0);
	let durationSec = $state(0);
	let playbackRate = $state(1.0);
	let videoEl = $state<HTMLVideoElement | null>(null);

	const videoSrc = $derived(
		mounted?.engine === 'engine_b' && mounted.local_video_path
			? convertFileSrc(mounted.local_video_path)
			: null
	);

	function formatTime(sec: number): string {
		if (!Number.isFinite(sec) || sec <= 0) {
			return '0:00';
		}
		const total = Math.floor(sec);
		const hours = Math.floor(total / 3600);
		const minutes = Math.floor((total % 3600) / 60);
		const seconds = total % 60;
		const paddedSec = String(seconds).padStart(2, '0');
		if (hours > 0) {
			return `${hours}:${String(minutes).padStart(2, '0')}:${paddedSec}`;
		}
		return `${minutes}:${paddedSec}`;
	}

	function clampTime(targetSec: number): number {
		const nonNegative = Math.max(0, targetSec);
		const maxDuration =
			videoEl && Number.isFinite(videoEl.duration) && videoEl.duration > 0
				? videoEl.duration
				: durationSec;
		return maxDuration > 0 ? Math.min(nonNegative, maxDuration) : nonNegative;
	}

	function applyPlaybackSnapshot(snapshot: PipPlaybackSnapshot): void {
		mounted = snapshot.mounted;
		isPlaying = snapshot.isPlaying;
		currentTimeSec = snapshot.currentTimeSec;
		durationSec = snapshot.durationSec;
		playbackRate = snapshot.playbackRate;

		if (!videoEl) {
			return;
		}
		videoEl.playbackRate = playbackRate;
		if (Math.abs(videoEl.currentTime - currentTimeSec) > VIDEO_SYNC_DRIFT_SEC) {
			videoEl.currentTime = clampTime(currentTimeSec);
		}
		if (isPlaying && videoEl.paused) {
			void videoEl.play().catch(() => undefined);
		} else if (!isPlaying && !videoEl.paused) {
			videoEl.pause();
		}
	}

	function applyPlayerAction(action: PlayerAction): void {
		switch (action.kind) {
			case 'play':
				isPlaying = true;
				if (videoEl) {
					void videoEl.play().catch(() => undefined);
				}
				return;

			case 'pause':
				isPlaying = false;
				videoEl?.pause();
				return;

			case 'toggle_play':
				isPlaying = !isPlaying;
				if (videoEl) {
					if (isPlaying) {
						void videoEl.play().catch(() => undefined);
					} else {
						videoEl.pause();
					}
				}
				return;

			case 'seek': {
				const target = clampTime(action.position_sec);
				currentTimeSec = target;
				if (videoEl) {
					videoEl.currentTime = target;
				}
				return;
			}

			case 'seek_relative': {
				const base = videoEl ? videoEl.currentTime : currentTimeSec;
				const target = clampTime(base + action.delta_sec);
				currentTimeSec = target;
				if (videoEl) {
					videoEl.currentTime = target;
				}
				return;
			}

			case 'set_rate':
				playbackRate = action.rate;
				if (videoEl) {
					videoEl.playbackRate = action.rate;
				}
				return;

			case 'set_volume':
			case 'toggle_mute':
			case 'set_loop':
				return;

			default: {
				const _exhaustive: never = action;
				return _exhaustive;
			}
		}
	}

	$effect(() => {
		if (!isTauri()) {
			return;
		}

		let active = true;
		const unlisteners: UnlistenFn[] = [];

		function register<T>(eventName: string, handler: (payload: T) => void): void {
			void getCurrentWebview().listen<T>(eventName, (event) => {
				if (active) {
					handler(event.payload);
				}
			})
				.then((unlisten) => {
					if (active) {
						unlisteners.push(unlisten);
					} else {
						unlisten();
					}
				})
				.catch(() => undefined);
		}

		register<PipHoverPayload>(PIP_HOVER_EVENT, (payload) => {
			interactive = payload.interactive;
			opacity = payload.opacity;
		});
		register<PipPlaybackSnapshot>(PIP_SYNC_EVENT, applyPlaybackSnapshot);
		register<PlayerAction>(PLAYER_CONTROL_EVENT, applyPlayerAction);

		void emitTo('main', PIP_READY_EVENT).catch(() => undefined);

		return () => {
			active = false;
			for (const unlisten of unlisteners) {
				unlisten();
			}
		};
	});

	function handleLoadedMetadata(): void {
		if (!videoEl) {
			return;
		}
		if (Number.isFinite(videoEl.duration) && videoEl.duration > 0) {
			durationSec = videoEl.duration;
		}
		if (currentTimeSec > 0) {
			videoEl.currentTime = clampTime(currentTimeSec);
		}
		videoEl.playbackRate = playbackRate;
		if (isPlaying) {
			void videoEl.play().catch(() => undefined);
		}
	}

	async function dispatchAction(action: PlayerAction): Promise<void> {
		if (!isTauri()) {
			applyPlayerAction(action);
			return;
		}
		try {
			await playerControl(action);
		} catch {
			// Main window surfaces playback command failures.
		}
	}

	async function handleClosePip(): Promise<void> {
		if (!isTauri()) {
			return;
		}
		try {
			await togglePipMode(false);
		} catch {
			// Window teardown may already be in progress.
		}
	}
</script>

<div class="h-screen w-screen overflow-hidden bg-transparent select-none">
	<div
		style:opacity={opacity}
		class="flex h-full w-full flex-col overflow-hidden rounded-lg bg-[#1C1C1C]/95 text-[var(--text-primary)] ring-1 ring-inset ring-white/15 transition-opacity duration-150 ease-out"
	>
		<header
			data-tauri-drag-region
			class="flex h-9 shrink-0 items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[#252525]/95 px-2"
		>
			<div data-tauri-drag-region class="flex min-w-0 items-center gap-1.5">
				<span
					title={interactive ? 'Interactive controls active' : 'Click-through active'}
					class="pointer-events-none inline-flex h-5 items-center gap-1 rounded px-1.5 text-[10px] font-medium {interactive
						? 'bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
						: 'bg-white/[0.06] text-[var(--text-secondary)]'}"
				>
					{#if interactive}
						<LockOpen class="h-3 w-3 shrink-0" />
						<span>Hover</span>
					{:else}
						<Lock class="h-3 w-3 shrink-0" />
						<span>Ghost</span>
					{/if}
				</span>

				<span class="pointer-events-none truncate text-[11px] font-medium text-[var(--text-secondary)]">
					{mounted?.title ?? 'Lectra Mini PiP'}
				</span>
			</div>

			<div class="flex shrink-0 items-center gap-1">
				<button
					type="button"
					disabled={mounted === null}
					onclick={() => void dispatchAction({ kind: 'seek_relative', delta_sec: -10 })}
					aria-label="Seek back 10 seconds"
					title="-10s"
					class="inline-flex h-6 items-center gap-0.5 rounded-[5px] px-1.5 text-[11px] text-[var(--text-secondary)] transition-colors hover:bg-white/[0.1] hover:text-[var(--text-primary)] disabled:cursor-not-allowed disabled:opacity-40"
				>
					<RotateCcw class="h-3 w-3" />
					<span>10</span>
				</button>

				<button
					type="button"
					disabled={mounted === null}
					onclick={() => void dispatchAction({ kind: 'toggle_play' })}
					aria-label={isPlaying ? 'Pause' : 'Play'}
					title={isPlaying ? 'Pause' : 'Play'}
					class="inline-flex h-6 w-6 items-center justify-center rounded-[5px] bg-white/[0.08] text-[var(--text-primary)] transition-colors hover:bg-[var(--accent-primary)]/25 hover:text-[var(--accent-primary)] disabled:cursor-not-allowed disabled:opacity-40"
				>
					{#if isPlaying}
						<Pause class="h-3.5 w-3.5" />
					{:else}
						<Play class="h-3.5 w-3.5" />
					{/if}
				</button>

				<button
					type="button"
					disabled={mounted === null}
					onclick={() => void dispatchAction({ kind: 'seek_relative', delta_sec: 10 })}
					aria-label="Seek forward 10 seconds"
					title="+10s"
					class="inline-flex h-6 items-center gap-0.5 rounded-[5px] px-1.5 text-[11px] text-[var(--text-secondary)] transition-colors hover:bg-white/[0.1] hover:text-[var(--text-primary)] disabled:cursor-not-allowed disabled:opacity-40"
				>
					<span>10</span>
					<RotateCw class="h-3 w-3" />
				</button>

				<button
					type="button"
					onclick={() => void handleClosePip()}
					aria-label="Close Mini PiP"
					title="Close Mini PiP"
					class="inline-flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--text-secondary)] transition-colors hover:bg-[#C42B1C] hover:text-white"
				>
					<X class="h-3.5 w-3.5" />
				</button>
			</div>
		</header>

		<div class="relative flex min-h-0 flex-1 items-center justify-center overflow-hidden bg-transparent">
			{#if videoSrc}
				<video
					bind:this={videoEl}
					src={videoSrc}
					muted
					playsinline
					preload="metadata"
					onloadedmetadata={handleLoadedMetadata}
					ontimeupdate={() => {
						if (videoEl) {
							currentTimeSec = videoEl.currentTime;
						}
					}}
					class="h-full w-full bg-black object-contain"
				>
					<track kind="captions" />
				</video>
			{:else if mounted}
				<div class="flex max-w-full flex-col items-center gap-2 px-4 text-center">
					<div class="flex items-center gap-1.5 text-[11px] font-medium text-[var(--accent-primary)]">
						<ShieldCheck class="h-3.5 w-3.5 shrink-0" />
						<span>{mounted.is_drm_protected ? 'DRM · Live WebView' : 'Live WebView'}</span>
					</div>
					<p class="line-clamp-2 text-xs font-medium text-[var(--text-primary)]">
						{mounted.title}
					</p>
					<div class="flex items-center gap-2 font-mono text-[11px] text-[var(--text-secondary)]">
						<span>{isPlaying ? 'Playing' : 'Paused'}</span>
						<span>·</span>
						<span>{formatTime(currentTimeSec)} / {formatTime(durationSec)}</span>
						<span>·</span>
						<span>{playbackRate}x</span>
					</div>
				</div>
			{:else}
				<div class="flex flex-col items-center gap-1.5 px-4 text-center">
					<MonitorPlay class="h-5 w-5 text-[var(--accent-primary)] opacity-85" />
					<p class="text-xs font-medium text-[var(--text-primary)]">No active lesson</p>
					<p class="text-[11px] text-[var(--text-secondary)]">
						Hover the top bar to drag or control playback.
					</p>
				</div>
			{/if}
		</div>
	</div>
</div>
