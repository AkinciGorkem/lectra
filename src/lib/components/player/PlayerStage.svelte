<script lang="ts">
	import { convertFileSrc, isTauri } from '@tauri-apps/api/core';
	import type { UnlistenFn } from '@tauri-apps/api/event';
	import { getCurrentWebview } from '@tauri-apps/api/webview';
	import { HardDrive, MonitorPlay, ShieldCheck, TriangleAlert, X } from 'lucide-svelte';
	import { PLAYER_CONTROL_EVENT } from '../../ipc';
	import { overlayStore } from '../../state/overlay.svelte';
	import { playerStore } from '../../state/player.svelte';
	import type { LogicalRect, PlayerAction } from '../../types';
	import DualSubtitleStrip from './DualSubtitleStrip.svelte';
	import StageAnchor from './StageAnchor.svelte';
	import TransportBar from './TransportBar.svelte';

	interface PlayerStageProps {
		primarySubtitle?: string | null;
		secondarySubtitle?: string | null;
		primaryLang?: string;
		secondaryLang?: string;
	}

	const MAX_NATURAL_DELTA_SEC = 10;
	const INTERACTIVE_TAGS = new Set(['INPUT', 'TEXTAREA', 'SELECT', 'BUTTON', 'A']);

	let {
		primarySubtitle = null,
		secondarySubtitle = null,
		primaryLang = 'EN',
		secondaryLang
	}: PlayerStageProps = $props();

	function isInteractiveOrEditorTarget(target: EventTarget | null): boolean {
		const el =
			target instanceof HTMLElement
				? target
				: document.activeElement instanceof HTMLElement
					? document.activeElement
					: null;
		if (!el) {
			return false;
		}
		if (INTERACTIVE_TAGS.has(el.tagName) || el.isContentEditable) {
			return true;
		}
		return el.closest('.note-editor, .command-palette, [role="dialog"], [contenteditable="true"]') !== null;
	}

	let videoEl = $state<HTMLVideoElement | null>(null);
	let subtitlesVisible = $state(true);
	let lastObservedTimeSec: number | null = null;

	const mounted = $derived(playerStore.mounted);
	const isEngineA = $derived(mounted?.engine === 'engine_a');
	const isEngineB = $derived(mounted?.engine === 'engine_b');
	const videoSrc = $derived(
		mounted?.engine === 'engine_b' && mounted.local_video_path
			? convertFileSrc(mounted.local_video_path)
			: null
	);

	function measureStageRect(): LogicalRect {
		const el = document.getElementById('player-stage-anchor');
		if (!el) {
			return { x: 0, y: 0, width: 0, height: 0 };
		}
		const bounds = el.getBoundingClientRect();
		return {
			x: bounds.left,
			y: bounds.top,
			width: Math.max(0, bounds.width),
			height: Math.max(0, bounds.height)
		};
	}

	function clampTargetTime(video: HTMLVideoElement | null, targetSec: number): number {
		const nonNegative = Math.max(0, targetSec);
		const duration =
			video && Number.isFinite(video.duration) && video.duration > 0
				? video.duration
				: playerStore.durationSec;
		return duration > 0 ? Math.min(nonNegative, duration) : nonNegative;
	}

	function applyPlayerAction(action: PlayerAction): void {
		const video = isEngineB ? videoEl : null;

		switch (action.kind) {
			case 'play':
				if (video) {
					void video.play().catch(() => undefined);
				} else {
					playerStore.syncPlaying(true);
				}
				return;

			case 'pause':
				if (video) {
					video.pause();
				} else {
					playerStore.syncPlaying(false);
				}
				return;

			case 'toggle_play':
				if (video) {
					if (video.paused) {
						void video.play().catch(() => undefined);
					} else {
						video.pause();
					}
				} else {
					playerStore.syncPlaying(!playerStore.isPlaying);
				}
				return;

			case 'seek': {
				const target = clampTargetTime(video, action.position_sec);
				if (video) {
					video.currentTime = target;
					lastObservedTimeSec = target;
				}
				playerStore.syncCurrentTime(target);
				return;
			}

			case 'seek_relative': {
				const base = video ? video.currentTime : playerStore.currentTimeSec;
				const target = clampTargetTime(video, base + action.delta_sec);
				if (video) {
					video.currentTime = target;
					lastObservedTimeSec = target;
				}
				playerStore.syncCurrentTime(target);
				return;
			}

			case 'set_rate':
				playerStore.syncRate(action.rate);
				if (video) {
					video.playbackRate = playerStore.playbackRate;
				}
				return;

			case 'set_volume':
				playerStore.syncVolume(action.volume);
				if (video) {
					video.volume = playerStore.volume;
				}
				return;

			case 'toggle_mute':
				playerStore.syncMuted(!playerStore.muted);
				if (video) {
					video.muted = playerStore.muted;
				}
				return;

			case 'set_loop':
				playerStore.syncLoop(action.start_sec, action.end_sec);
				if (
					video &&
					playerStore.loopA !== null &&
					playerStore.loopB !== null &&
					video.currentTime >= playerStore.loopB
				) {
					video.currentTime = playerStore.loopA;
					lastObservedTimeSec = playerStore.loopA;
				}
				return;

			default: {
				const _exhaustive: never = action;
				return _exhaustive;
			}
		}
	}

	$effect(() => {
		if (!videoEl) {
			return;
		}
		if (Math.abs(videoEl.playbackRate - playerStore.playbackRate) > 0.001) {
			videoEl.playbackRate = playerStore.playbackRate;
		}
		if (Math.abs(videoEl.volume - playerStore.volume) > 0.001) {
			videoEl.volume = playerStore.volume;
		}
		if (videoEl.muted !== playerStore.muted) {
			videoEl.muted = playerStore.muted;
		}
	});

	$effect(() => {
		if (!isTauri()) {
			return;
		}

		let disposed = false;
		let unlisten: UnlistenFn | null = null;

		void getCurrentWebview().listen<PlayerAction>(PLAYER_CONTROL_EVENT, (event) => {
			if (!disposed) {
				applyPlayerAction(event.payload);
			}
		}).then((fn) => {
			if (disposed) {
				fn();
			} else {
				unlisten = fn;
			}
		});

		return () => {
			disposed = true;
			unlisten?.();
		};
	});

	$effect(() => {
		const onKeyDown = (event: KeyboardEvent): void => {
			if (
				event.code !== 'Space' ||
				event.repeat ||
				event.ctrlKey ||
				event.altKey ||
				event.metaKey ||
				!playerStore.mounted ||
				overlayStore.hasActiveOverlay ||
				isInteractiveOrEditorTarget(event.target)
			) {
				return;
			}
			event.preventDefault();
			void playerStore.togglePlay();
		};

		window.addEventListener('keydown', onKeyDown);
		return () => {
			window.removeEventListener('keydown', onKeyDown);
		};
	});

	function handleLoadedMetadata(): void {
		if (!videoEl) {
			return;
		}
		if (Number.isFinite(videoEl.duration) && videoEl.duration > 0) {
			playerStore.syncDuration(videoEl.duration);
		}
		const resumeAt = playerStore.currentTimeSec;
		if (resumeAt > 0 && (!Number.isFinite(videoEl.duration) || resumeAt < videoEl.duration)) {
			videoEl.currentTime = resumeAt;
		}
		videoEl.playbackRate = playerStore.playbackRate;
		videoEl.volume = playerStore.volume;
		videoEl.muted = playerStore.muted;
		lastObservedTimeSec = videoEl.currentTime;
	}

	function handleVideoTimeUpdate(): void {
		if (!videoEl) {
			return;
		}
		const current = videoEl.currentTime;

		if (
			playerStore.loopA !== null &&
			playerStore.loopB !== null &&
			current >= playerStore.loopB
		) {
			videoEl.currentTime = playerStore.loopA;
			lastObservedTimeSec = playerStore.loopA;
			playerStore.handleTimeUpdate(playerStore.loopA, 0);
			return;
		}

		const rawDelta = lastObservedTimeSec !== null ? current - lastObservedTimeSec : 0;
		const deltaSec = rawDelta > 0 && rawDelta <= MAX_NATURAL_DELTA_SEC ? rawDelta : 0;
		lastObservedTimeSec = current;
		playerStore.handleTimeUpdate(current, deltaSec);
	}

	function handleRateChange(): void {
		if (!videoEl) {
			return;
		}
		playerStore.syncRate(videoEl.playbackRate);
	}

	function handleVolumeChange(): void {
		if (!videoEl) {
			return;
		}
		playerStore.syncVolume(videoEl.volume);
		playerStore.syncMuted(videoEl.muted);
	}

	function handleVideoError(): void {
		playerStore.syncPlaying(false);
		playerStore.setError(
			'Offline video failed to decode. Try toggling H.264 compatibility mode.'
		);
	}

	function handleToggleForceH264(): void {
		void playerStore.toggleForceH264(measureStageRect());
	}

	function toggleSubtitles(): void {
		subtitlesVisible = !subtitlesVisible;
	}
</script>

<div class="flex h-full min-h-0 flex-1 flex-col">
	<div
		class="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--border-subtle)] px-4 py-2.5"
	>
		<div
			class="flex min-w-0 items-center gap-2 text-xs font-medium tracking-wide text-[var(--text-secondary)]"
		>
			<MonitorPlay class="h-3.5 w-3.5 shrink-0 text-[var(--accent-primary)]" />
			<span class={mounted ? 'truncate normal-case text-[var(--text-primary)]' : 'uppercase'}>
				{mounted ? mounted.title : 'Stage'}
			</span>
		</div>

		<div class="flex shrink-0 items-center gap-2">
			{#if isEngineA && mounted}
				<span
					class="inline-flex items-center gap-1 rounded-[5px] border px-2 py-0.5 text-[11px] font-medium {mounted.is_drm_protected
						? 'border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] text-[var(--status-warning)]'
						: 'border-[var(--border-subtle)] bg-[var(--surface-elevated)] text-[var(--text-secondary)]'}"
				>
					<ShieldCheck class="h-3 w-3" />
					<span>{mounted.is_drm_protected ? 'DRM · Live WebView' : 'Live WebView'}</span>
				</span>
			{:else if isEngineB}
				<span
					class="inline-flex items-center gap-1 rounded-[5px] border border-[var(--accent-primary)]/35 bg-[var(--accent-subtle)] px-2 py-0.5 text-[11px] font-medium text-[var(--accent-primary)]"
				>
					<HardDrive class="h-3 w-3" />
					<span>Offline · Engine B</span>
				</span>
			{/if}
		</div>
	</div>

	{#if playerStore.errorMessage}
		<div
			role="alert"
			class="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-3 py-1.5 text-xs text-[var(--status-danger)]"
		>
			<div class="flex min-w-0 items-center gap-2">
				<TriangleAlert class="h-3.5 w-3.5 shrink-0" />
				<span class="truncate">{playerStore.errorMessage}</span>
			</div>
			<button
				type="button"
				onclick={() => playerStore.dismissError()}
				aria-label="Dismiss player error"
				class="rounded p-0.5 hover:bg-white/10"
			>
				<X class="h-3.5 w-3.5" />
			</button>
		</div>
	{/if}

	<StageAnchor
		class="flex min-h-0 flex-1 flex-col items-center justify-center overflow-hidden {isEngineA
			? 'bg-transparent'
			: isEngineB
				? 'bg-black'
				: 'gap-3 p-8 text-center'}"
	>
		{#if isEngineB && videoSrc}
			<video
				bind:this={videoEl}
				src={videoSrc}
				playsinline
				preload="metadata"
				onclick={() => void playerStore.togglePlay()}
				onloadedmetadata={handleLoadedMetadata}
				ontimeupdate={handleVideoTimeUpdate}
				onplay={() => playerStore.syncPlaying(true)}
				onpause={() => playerStore.syncPlaying(false)}
				onended={() => playerStore.syncPlaying(false)}
				onratechange={handleRateChange}
				onvolumechange={handleVolumeChange}
				onerror={handleVideoError}
				class="h-full w-full cursor-pointer bg-black object-contain"
			>
				<track kind="captions" />
			</video>
		{:else if isEngineA && mounted}
			<div class="pointer-events-none flex flex-col items-center gap-2 px-6 text-center opacity-70">
				<ShieldCheck class="h-6 w-6 text-[var(--status-warning)]" />
				<p class="text-xs font-medium text-[var(--text-primary)]">
					{mounted.is_drm_protected
						? 'Protected lesson opened in Engine A'
						: 'Live lesson opened in Engine A'}
				</p>
			</div>
		{:else}
			<div class="fluent-card flex h-12 w-12 items-center justify-center rounded-xl">
				<MonitorPlay class="h-5 w-5 text-[var(--accent-primary)]" />
			</div>
			<div class="max-w-sm space-y-1">
				<h1 class="text-base font-semibold text-[var(--text-primary)]">Ready for your next lesson</h1>
				<p class="text-xs leading-relaxed text-[var(--text-secondary)]">
					Select a lesson once a course is synced to start watching and coding along.
				</p>
			</div>
		{/if}
	</StageAnchor>

	<DualSubtitleStrip
		primaryText={primarySubtitle}
		secondaryText={secondarySubtitle}
		{primaryLang}
		{secondaryLang}
		visible={subtitlesVisible}
		onToggleVisible={toggleSubtitles}
	/>

	<TransportBar
		hasLecture={mounted !== null}
		supportsLoop={isEngineB}
		isPlaying={playerStore.isPlaying}
		currentTimeSec={playerStore.currentTimeSec}
		durationSec={playerStore.durationSec}
		playbackRate={playerStore.playbackRate}
		ratePresets={playerStore.ratePresets}
		volume={playerStore.volume}
		muted={playerStore.muted}
		loopA={playerStore.loopA}
		loopB={playerStore.loopB}
		forceH264={playerStore.forceH264}
		mounting={playerStore.mounting}
		{subtitlesVisible}
		onTogglePlay={() => void playerStore.togglePlay()}
		onSeekTo={(sec) => void playerStore.seekTo(sec)}
		onSeekBy={(delta) => void playerStore.seekBy(delta)}
		onSetRate={(rate) => void playerStore.setRate(rate)}
		onSetVolume={(volume) => void playerStore.setVolume(volume)}
		onToggleMute={() => void playerStore.toggleMute()}
		onSetLoopA={() => void playerStore.setLoopA(playerStore.currentTimeSec)}
		onSetLoopB={() => void playerStore.setLoopB(playerStore.currentTimeSec)}
		onClearLoop={() => void playerStore.clearLoop()}
		onToggleForceH264={handleToggleForceH264}
		onToggleSubtitles={toggleSubtitles}
	/>
</div>
