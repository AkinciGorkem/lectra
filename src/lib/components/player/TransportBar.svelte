<script lang="ts">
	import {
		Captions,
		Film,
		Pause,
		Play,
		Repeat,
		RotateCcw,
		RotateCw,
		Volume1,
		Volume2,
		VolumeX,
		X
	} from 'lucide-svelte';

	interface TransportBarProps {
		hasLecture: boolean;
		supportsLoop: boolean;
		isPlaying: boolean;
		currentTimeSec: number;
		durationSec: number;
		playbackRate: number;
		ratePresets: readonly number[];
		volume: number;
		muted: boolean;
		loopA: number | null;
		loopB: number | null;
		forceH264: boolean;
		mounting: boolean;
		subtitlesVisible: boolean;
		onTogglePlay: () => void;
		onSeekTo: (sec: number) => void;
		onSeekBy: (deltaSec: number) => void;
		onSetRate: (rate: number) => void;
		onSetVolume: (volume: number) => void;
		onToggleMute: () => void;
		onSetLoopA: () => void;
		onSetLoopB: () => void;
		onClearLoop: () => void;
		onToggleForceH264: () => void;
		onToggleSubtitles: () => void;
	}

	let {
		hasLecture,
		supportsLoop,
		isPlaying,
		currentTimeSec,
		durationSec,
		playbackRate,
		ratePresets,
		volume,
		muted,
		loopA,
		loopB,
		forceH264,
		mounting,
		subtitlesVisible,
		onTogglePlay,
		onSeekTo,
		onSeekBy,
		onSetRate,
		onSetVolume,
		onToggleMute,
		onSetLoopA,
		onSetLoopB,
		onClearLoop,
		onToggleForceH264,
		onToggleSubtitles
	}: TransportBarProps = $props();

	const safeDuration = $derived(Number.isFinite(durationSec) && durationSec > 0 ? durationSec : 0);
	const clampedCurrent = $derived(
		safeDuration > 0
			? Math.min(Math.max(0, currentTimeSec), safeDuration)
			: Math.max(0, currentTimeSec)
	);
	const progressPct = $derived(safeDuration > 0 ? (clampedCurrent / safeDuration) * 100 : 0);
	const loopAPct = $derived(
		safeDuration > 0 && loopA !== null
			? Math.min(100, Math.max(0, (loopA / safeDuration) * 100))
			: null
	);
	const loopBPct = $derived(
		safeDuration > 0 && loopB !== null
			? Math.min(100, Math.max(0, (loopB / safeDuration) * 100))
			: null
	);
	const loopRange = $derived(
		loopAPct !== null && loopBPct !== null && loopBPct > loopAPct
			? { left: loopAPct, width: loopBPct - loopAPct }
			: null
	);
	const effectiveVolume = $derived(muted ? 0 : Math.min(1, Math.max(0, volume)));

	function formatTime(sec: number): string {
		if (!Number.isFinite(sec) || sec <= 0) {
			return '0:00';
		}
		const totalSeconds = Math.floor(sec);
		const hours = Math.floor(totalSeconds / 3600);
		const minutes = Math.floor((totalSeconds % 3600) / 60);
		const seconds = totalSeconds % 60;
		const paddedSec = String(seconds).padStart(2, '0');
		if (hours > 0) {
			return `${hours}:${String(minutes).padStart(2, '0')}:${paddedSec}`;
		}
		return `${minutes}:${paddedSec}`;
	}

	function handleSeekInput(event: Event & { currentTarget: HTMLInputElement }): void {
		const parsed = Number(event.currentTarget.value);
		if (Number.isFinite(parsed)) {
			onSeekTo(parsed);
		}
	}

	function handleRateSelect(event: Event & { currentTarget: HTMLSelectElement }): void {
		const parsed = Number(event.currentTarget.value);
		if (Number.isFinite(parsed)) {
			onSetRate(parsed);
		}
	}

	function handleVolumeInput(event: Event & { currentTarget: HTMLInputElement }): void {
		const parsed = Number(event.currentTarget.value);
		if (!Number.isFinite(parsed)) {
			return;
		}
		if (muted && parsed > 0) {
			onToggleMute();
		}
		onSetVolume(parsed);
	}
</script>

<div
	role="region"
	aria-label="Playback transport controls"
	class="flex shrink-0 flex-col gap-1.5 border-t border-[var(--border-subtle)] bg-[var(--surface-elevated)] px-3 py-2 text-xs select-none"
>
	<div class="flex items-center gap-2.5">
		<div class="relative flex h-5 min-w-0 flex-1 items-center">
			<div class="pointer-events-none h-1.5 w-full overflow-hidden rounded-full bg-white/12">
				<div
					class="h-full rounded-full bg-[var(--accent-primary)] transition-[width] duration-75"
					style:width={`${progressPct}%`}
				></div>
			</div>

			{#if loopRange}
				<div
					class="pointer-events-none absolute top-1/2 h-2.5 -translate-y-1/2 rounded-[2px] border-x-2 border-[var(--status-warning)] bg-[var(--status-warning)]/35"
					style:left={`${loopRange.left}%`}
					style:width={`${loopRange.width}%`}
				></div>
			{:else if loopAPct !== null}
				<div
					class="pointer-events-none absolute top-1/2 h-3 w-0.5 -translate-x-1/2 -translate-y-1/2 rounded-full bg-[var(--status-warning)]"
					style:left={`${loopAPct}%`}
				></div>
			{:else if loopBPct !== null}
				<div
					class="pointer-events-none absolute top-1/2 h-3 w-0.5 -translate-x-1/2 -translate-y-1/2 rounded-full bg-[var(--status-warning)]"
					style:left={`${loopBPct}%`}
				></div>
			{/if}

			<input
				type="range"
				min={0}
				max={safeDuration > 0 ? safeDuration : 1}
				step={0.25}
				value={clampedCurrent}
				disabled={!hasLecture || safeDuration <= 0}
				oninput={handleSeekInput}
				aria-label="Seek playback position"
				aria-valuetext={`${formatTime(clampedCurrent)} of ${formatTime(safeDuration)}`}
				class="transport-scrubber absolute inset-0 h-full w-full cursor-pointer appearance-none bg-transparent disabled:cursor-not-allowed disabled:opacity-40"
			/>
		</div>

		<span class="shrink-0 font-mono text-[11px] tabular-nums text-[var(--text-secondary)]">
			{formatTime(clampedCurrent)} / {formatTime(safeDuration)}
		</span>
	</div>

	<div class="flex flex-wrap items-center justify-between gap-2">
		<div class="flex items-center gap-1.5">
			<button
				type="button"
				disabled={!hasLecture}
				onclick={onTogglePlay}
				aria-label={isPlaying ? 'Pause' : 'Play'}
				title={isPlaying ? 'Pause (Space)' : 'Play (Space)'}
				class="inline-flex h-7 w-7 items-center justify-center rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-elevated-alt)] text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-hover)] disabled:cursor-not-allowed disabled:opacity-40"
			>
				{#if isPlaying}
					<Pause class="h-3.5 w-3.5" />
				{:else}
					<Play class="h-3.5 w-3.5" />
				{/if}
			</button>

			<button
				type="button"
				disabled={!hasLecture}
				onclick={() => onSeekBy(-10)}
				aria-label="Seek back 10 seconds"
				title="-10s"
				class="inline-flex h-7 items-center gap-1 rounded-[6px] border border-[var(--border-subtle)] px-2 text-[11px] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:cursor-not-allowed disabled:opacity-40"
			>
				<RotateCcw class="h-3 w-3" />
				<span>10s</span>
			</button>

			<button
				type="button"
				disabled={!hasLecture}
				onclick={() => onSeekBy(10)}
				aria-label="Seek forward 10 seconds"
				title="+10s"
				class="inline-flex h-7 items-center gap-1 rounded-[6px] border border-[var(--border-subtle)] px-2 text-[11px] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:cursor-not-allowed disabled:opacity-40"
			>
				<span>10s</span>
				<RotateCw class="h-3 w-3" />
			</button>

			<div class="ml-1 flex items-center gap-1.5">
				<button
					type="button"
					disabled={!hasLecture}
					onclick={onToggleMute}
					aria-label={muted || effectiveVolume === 0 ? 'Unmute' : 'Mute'}
					title={muted || effectiveVolume === 0 ? 'Unmute' : 'Mute'}
					class="inline-flex h-7 w-7 items-center justify-center rounded-[6px] border border-[var(--border-subtle)] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:cursor-not-allowed disabled:opacity-40"
				>
					{#if muted || effectiveVolume === 0}
						<VolumeX class="h-3.5 w-3.5" />
					{:else if effectiveVolume < 0.5}
						<Volume1 class="h-3.5 w-3.5" />
					{:else}
						<Volume2 class="h-3.5 w-3.5" />
					{/if}
				</button>

				<input
					type="range"
					min={0}
					max={1}
					step={0.05}
					value={effectiveVolume}
					disabled={!hasLecture}
					oninput={handleVolumeInput}
					aria-label="Volume"
					class="h-1 w-16 cursor-pointer accent-[var(--accent-primary)] disabled:cursor-not-allowed disabled:opacity-40"
				/>
			</div>
		</div>

		<div class="flex flex-wrap items-center gap-1.5">
			<div class="flex items-center gap-1">
				<button
					type="button"
					disabled={!hasLecture || !supportsLoop}
					onclick={onSetLoopA}
					title={supportsLoop
						? 'Set A-B loop start (A)'
						: 'A-B loop is available during offline Engine B playback'}
					class="inline-flex h-7 items-center gap-1 rounded-[6px] border px-2 font-mono text-[11px] transition-colors disabled:cursor-not-allowed disabled:opacity-40 {loopA !==
					null
						? 'border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] text-[var(--status-warning)]'
						: 'border-[var(--border-subtle)] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
				>
					<Repeat class="h-3 w-3" />
					<span>A{loopA !== null ? ` ${formatTime(loopA)}` : ''}</span>
				</button>

				<button
					type="button"
					disabled={!hasLecture || !supportsLoop}
					onclick={onSetLoopB}
					title={supportsLoop
						? 'Set A-B loop end (B)'
						: 'A-B loop is available during offline Engine B playback'}
					class="inline-flex h-7 items-center gap-1 rounded-[6px] border px-2 font-mono text-[11px] transition-colors disabled:cursor-not-allowed disabled:opacity-40 {loopB !==
					null
						? 'border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] text-[var(--status-warning)]'
						: 'border-[var(--border-subtle)] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
				>
					<span>B{loopB !== null ? ` ${formatTime(loopB)}` : ''}</span>
				</button>

				<button
					type="button"
					disabled={!hasLecture || !supportsLoop || (loopA === null && loopB === null)}
					onclick={onClearLoop}
					aria-label="Clear A-B loop"
					title="Clear A-B loop"
					class="inline-flex h-7 w-7 items-center justify-center rounded-[6px] border border-[var(--border-subtle)] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:cursor-not-allowed disabled:opacity-40"
				>
					<X class="h-3 w-3" />
				</button>
			</div>

			<label class="inline-flex items-center">
				<span class="sr-only">Playback speed</span>
				<select
					aria-label="Playback speed"
					disabled={!hasLecture}
					value={String(playbackRate)}
					onchange={handleRateSelect}
					class="h-7 rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 font-mono text-[11px] text-[var(--text-primary)] focus:border-[var(--accent-primary)] focus:outline-none disabled:cursor-not-allowed disabled:opacity-40"
				>
					{#each ratePresets as preset (preset)}
						<option value={String(preset)}>{preset}x</option>
					{/each}
				</select>
			</label>

			<button
				type="button"
				aria-pressed={forceH264}
				disabled={mounting}
				onclick={onToggleForceH264}
				title="Force H.264 stream / codec compatibility mode"
				class="inline-flex h-7 items-center gap-1 rounded-[6px] border px-2 text-[11px] font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-50 {forceH264
					? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
					: 'border-[var(--border-subtle)] bg-[var(--surface-base)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)]'}"
			>
				<Film class="h-3 w-3" />
				<span>H.264</span>
			</button>

			<button
				type="button"
				aria-pressed={subtitlesVisible}
				aria-label={subtitlesVisible ? 'Hide dual subtitles' : 'Show dual subtitles'}
				title={subtitlesVisible ? 'Hide dual subtitles' : 'Show dual subtitles'}
				onclick={onToggleSubtitles}
				class="inline-flex h-7 items-center gap-1 rounded-[6px] border px-2 text-[11px] font-medium transition-colors {subtitlesVisible
					? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
					: 'border-[var(--border-subtle)] bg-[var(--surface-base)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)]'}"
			>
				<Captions class="h-3.5 w-3.5" />
				<span>CC</span>
			</button>
		</div>
	</div>
</div>

<style>
	.transport-scrubber::-webkit-slider-runnable-track {
		height: 6px;
		background: transparent;
	}

	.transport-scrubber::-webkit-slider-thumb {
		-webkit-appearance: none;
		appearance: none;
		width: 12px;
		height: 12px;
		margin-top: -3px;
		border-radius: 9999px;
		background: var(--accent-primary);
		border: 2px solid var(--surface-elevated);
		transition: transform 120ms ease;
	}

	.transport-scrubber:hover:not(:disabled)::-webkit-slider-thumb {
		transform: scale(1.15);
	}

	.transport-scrubber::-moz-range-track {
		height: 6px;
		background: transparent;
		border: none;
	}

	.transport-scrubber::-moz-range-thumb {
		width: 12px;
		height: 12px;
		border-radius: 9999px;
		background: var(--accent-primary);
		border: 2px solid var(--surface-elevated);
		transition: transform 120ms ease;
	}

	.transport-scrubber:hover:not(:disabled)::-moz-range-thumb {
		transform: scale(1.15);
	}
</style>
