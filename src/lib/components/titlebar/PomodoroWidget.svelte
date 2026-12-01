<script lang="ts">
	import { isTauri } from '@tauri-apps/api/core';
	import { Coffee, Pause, Play, RotateCcw, Timer } from 'lucide-svelte';
	import { recordPomodoroCompleted } from '../../ipc';
	import { formatAppError } from '../../types';

	type PomodoroPhase = 'focus' | 'break';

	interface PomodoroWidgetProps {
		courseId?: number | null;
		onPomodoroCompleted?: (dailyCount: number) => void;
	}

	const FOCUS_DURATION_SEC = 25 * 60;
	const BREAK_DURATION_SEC = 5 * 60;
	const TICK_INTERVAL_MS = 250;

	let { courseId = null, onPomodoroCompleted }: PomodoroWidgetProps = $props();

	let phase = $state<PomodoroPhase>('focus');
	let remainingSec = $state(FOCUS_DURATION_SEC);
	let running = $state(false);
	let completedSessions = $state(0);
	let errorMessage = $state<string | null>(null);
	let targetEndMs: number | null = null;

	const formattedRemaining = $derived.by(() => {
		const clamped = Math.max(0, Math.floor(remainingSec));
		const minutes = Math.floor(clamped / 60);
		const seconds = clamped % 60;
		return `${String(minutes).padStart(2, '0')}:${String(seconds).padStart(2, '0')}`;
	});

	const statusTitle = $derived.by(() => {
		if (errorMessage) {
			return `Pomodoro error: ${errorMessage}`;
		}
		const modeLabel = phase === 'focus' ? '25-minute Focus' : '5-minute Break';
		const sessionSuffix =
			completedSessions > 0 ? ` (${completedSessions} completed this session)` : '';
		return `${modeLabel} timer${sessionSuffix}`;
	});

	function phaseDuration(targetPhase: PomodoroPhase): number {
		return targetPhase === 'focus' ? FOCUS_DURATION_SEC : BREAK_DURATION_SEC;
	}

	async function persistFocusCompletion(): Promise<void> {
		const targetCourseId = courseId !== null && courseId > 0 ? courseId : 0;
		if (!isTauri()) {
			completedSessions += 1;
			onPomodoroCompleted?.(completedSessions);
			return;
		}
		try {
			const dailyCount = await recordPomodoroCompleted(targetCourseId);
			completedSessions += 1;
			errorMessage = null;
			onPomodoroCompleted?.(dailyCount);
		} catch (err: unknown) {
			errorMessage = formatAppError(err);
		}
	}

	function finishPhase(): void {
		running = false;
		targetEndMs = null;

		if (phase === 'focus') {
			phase = 'break';
			remainingSec = BREAK_DURATION_SEC;
			void persistFocusCompletion();
		} else {
			phase = 'focus';
			remainingSec = FOCUS_DURATION_SEC;
		}
	}

	function toggleRun(): void {
		errorMessage = null;
		if (running) {
			if (targetEndMs !== null) {
				remainingSec = Math.max(0, Math.ceil((targetEndMs - Date.now()) / 1000));
			}
			running = false;
			targetEndMs = null;
			return;
		}

		if (remainingSec <= 0) {
			remainingSec = phaseDuration(phase);
		}
		targetEndMs = Date.now() + remainingSec * 1000;
		running = true;
	}

	function resetTimer(): void {
		errorMessage = null;
		running = false;
		targetEndMs = null;
		remainingSec = phaseDuration(phase);
	}

	function togglePhase(): void {
		errorMessage = null;
		running = false;
		targetEndMs = null;
		phase = phase === 'focus' ? 'break' : 'focus';
		remainingSec = phaseDuration(phase);
	}

	$effect(() => {
		if (!running) {
			return;
		}

		const timer = setInterval(() => {
			if (targetEndMs === null) {
				return;
			}
			const nextSec = Math.max(0, Math.ceil((targetEndMs - Date.now()) / 1000));
			remainingSec = nextSec;
			if (nextSec <= 0) {
				finishPhase();
			}
		}, TICK_INTERVAL_MS);

		return () => {
			clearInterval(timer);
		};
	});
</script>

<div
	title={statusTitle}
	class="inline-flex h-6 items-center gap-1 rounded-[5px] border px-1.5 text-[11px] transition-colors {errorMessage
		? 'border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
		: running
			? phase === 'focus'
				? 'border-[var(--accent-primary)]/40 bg-[var(--accent-primary)]/12 text-[var(--text-primary)]'
				: 'border-[var(--status-success)]/40 bg-[var(--status-success)]/12 text-[var(--text-primary)]'
			: 'border-[var(--border-subtle)] bg-white/[0.03] text-[var(--text-secondary)]'}"
>
	<button
		type="button"
		onclick={togglePhase}
		aria-label={phase === 'focus' ? 'Switch to 5-minute break' : 'Switch to 25-minute focus'}
		title={phase === 'focus' ? 'Focus mode (click for Break)' : 'Break mode (click for Focus)'}
		class="inline-flex items-center gap-1 rounded px-1 py-0.5 text-[10px] font-medium transition-colors hover:bg-white/[0.08] {phase ===
		'focus'
			? 'text-[var(--accent-primary)]'
			: 'text-[var(--status-success)]'}"
	>
		{#if phase === 'focus'}
			<Timer class="h-3 w-3 shrink-0" />
			<span>Focus</span>
		{:else}
			<Coffee class="h-3 w-3 shrink-0" />
			<span>Break</span>
		{/if}
	</button>

	<span class="min-w-[34px] text-center font-mono text-[11px] font-semibold tabular-nums text-[var(--text-primary)]">
		{formattedRemaining}
	</span>

	{#if completedSessions > 0}
		<span
			class="rounded bg-white/[0.08] px-1 text-[10px] font-semibold tabular-nums text-[var(--accent-primary)]"
			title="{completedSessions} focus session(s) completed"
		>
			{completedSessions}
		</span>
	{/if}

	<button
		type="button"
		onclick={toggleRun}
		aria-label={running ? 'Pause Pomodoro timer' : 'Start Pomodoro timer'}
		title={running ? 'Pause' : 'Start'}
		class="flex h-4 w-4 items-center justify-center rounded text-[var(--text-secondary)] transition-colors hover:bg-white/[0.1] hover:text-[var(--text-primary)]"
	>
		{#if running}
			<Pause class="h-2.5 w-2.5" />
		{:else}
			<Play class="h-2.5 w-2.5" />
		{/if}
	</button>

	<button
		type="button"
		onclick={resetTimer}
		aria-label="Reset Pomodoro timer"
		title="Reset"
		class="flex h-4 w-4 items-center justify-center rounded text-[var(--text-secondary)] transition-colors hover:bg-white/[0.1] hover:text-[var(--text-primary)]"
	>
		<RotateCcw class="h-2.5 w-2.5" />
	</button>
</div>
