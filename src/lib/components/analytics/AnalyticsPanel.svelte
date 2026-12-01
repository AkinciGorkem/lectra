<script lang="ts">
	import { isTauri } from '@tauri-apps/api/core';
	import {
		CalendarDays,
		Check,
		ChevronLeft,
		ChevronRight,
		Clock,
		Copy,
		FileText,
		Flame,
		RefreshCw,
		Timer,
		Trophy,
		X
	} from 'lucide-svelte';
	import { exportPortfolioMarkdown, getStudyHeatmap } from '../../ipc';
	import { libraryStore, normalizeCompletionPercent } from '../../state/library.svelte';
	import {
		formatAppError,
		type CourseSummaryDto,
		type PortfolioExportDto,
		type StudyHeatmapDayDto,
		type StudyHeatmapDto
	} from '../../types';

	interface AnalyticsPanelProps {
		refreshTick?: number;
	}

	interface HeatmapColumn {
		weekIndex: number;
		monthLabel: string | null;
		cells: (StudyHeatmapDayDto | null)[];
	}

	const MIN_YEAR = 2000;
	const MAX_YEAR = 2100;
	const MONTH_LABELS = [
		'Jan',
		'Feb',
		'Mar',
		'Apr',
		'May',
		'Jun',
		'Jul',
		'Aug',
		'Sep',
		'Oct',
		'Nov',
		'Dec'
	] as const;

	const INTENSITY_CLASSES = [
		'bg-white/[0.05] border-white/[0.06]',
		'bg-[#60CDFF]/25 border-[#60CDFF]/30',
		'bg-[#60CDFF]/50 border-[#60CDFF]/55',
		'bg-[#60CDFF]/75 border-[#60CDFF]/80',
		'bg-[#60CDFF] border-[#7AD6FF]'
	] as const;

	const INTENSITY_LEGEND_TOOLTIPS = [
		'0s watched',
		'1s – 14m 59s',
		'15m – 44m 59s',
		'45m – 89m 59s',
		'90m+ watched'
	] as const;

	let { refreshTick = 0 }: AnalyticsPanelProps = $props();

	const currentYear = new Date().getFullYear();

	let selectedYear = $state(currentYear);
	let heatmap = $state<StudyHeatmapDto | null>(null);
	let loadingHeatmap = $state(false);
	let heatmapError = $state<string | null>(null);
	let hoveredDay = $state<StudyHeatmapDayDto | null>(null);

	let selectedCourseIds = $state<number[]>([]);
	let exportingPortfolio = $state(false);
	let portfolioError = $state<string | null>(null);
	let portfolio = $state<PortfolioExportDto | null>(null);
	let copiedMarkdown = $state(false);

	let heatmapRequestId = 0;
	let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

	const selectableCourses = $derived.by<CourseSummaryDto[]>(() => {
		const byId = new Map<number, CourseSummaryDto>();
		for (const course of libraryStore.courses) {
			const existing = byId.get(course.id);
			if (!existing || course.completion_ratio > existing.completion_ratio) {
				byId.set(course.id, course);
			}
		}
		return Array.from(byId.values()).sort(
			(a, b) => b.completion_ratio - a.completion_ratio || a.title.localeCompare(b.title)
		);
	});

	const selectedIdSet = $derived(new Set(selectedCourseIds));

	const yearOptions = $derived.by<number[]>(() => {
		const start = Math.max(MIN_YEAR, currentYear - 5);
		const end = Math.min(MAX_YEAR, currentYear + 1);
		const years: number[] = [];
		for (let y = end; y >= start; y -= 1) {
			years.push(y);
		}
		if (!years.includes(selectedYear)) {
			years.push(selectedYear);
			years.sort((a, b) => b - a);
		}
		return years;
	});

	const heatmapColumns = $derived.by<HeatmapColumn[]>(() => {
		if (!heatmap || heatmap.days.length === 0) {
			return [];
		}

		const janFirstWeekday = new Date(heatmap.year, 0, 1).getDay();
		const padded: (StudyHeatmapDayDto | null)[] = Array.from(
			{ length: janFirstWeekday },
			() => null
		);

		for (const day of heatmap.days) {
			padded.push(day);
		}

		const remainder = padded.length % 7;
		if (remainder !== 0) {
			for (let i = 0; i < 7 - remainder; i += 1) {
				padded.push(null);
			}
		}

		const columns: HeatmapColumn[] = [];
		const weekCount = padded.length / 7;

		for (let w = 0; w < weekCount; w += 1) {
			const cells = padded.slice(w * 7, w * 7 + 7);
			let monthLabel: string | null = null;

			for (const cell of cells) {
				if (cell && cell.day_iso.endsWith('-01')) {
					const monthIdx = Number(cell.day_iso.slice(5, 7)) - 1;
					monthLabel = MONTH_LABELS[monthIdx] ?? null;
					break;
				}
			}

			columns.push({
				weekIndex: w,
				monthLabel,
				cells
			});
		}

		return columns;
	});

	const totalHoursLabel = $derived.by(() => {
		const sec = heatmap?.total_watched_seconds ?? 0;
		return `${(sec / 3600).toFixed(1)}h`;
	});

	function formatHms(totalSeconds: number): string {
		const clamped = Math.max(0, Math.floor(Number.isFinite(totalSeconds) ? totalSeconds : 0));
		const hours = Math.floor(clamped / 3600);
		const minutes = Math.floor((clamped % 3600) / 60);
		const seconds = clamped % 60;
		return `${String(hours).padStart(2, '0')}:${String(minutes).padStart(2, '0')}:${String(seconds).padStart(2, '0')}`;
	}

	function intensityClass(level: number): string {
		const idx = Math.min(4, Math.max(0, Math.floor(level)));
		return INTENSITY_CLASSES[idx] ?? INTENSITY_CLASSES[0];
	}

	async function loadHeatmap(year: number): Promise<void> {
		if (!isTauri()) {
			return;
		}
		const requestId = ++heatmapRequestId;
		loadingHeatmap = true;
		heatmapError = null;

		try {
			const data = await getStudyHeatmap(year);
			if (requestId === heatmapRequestId) {
				heatmap = data;
				hoveredDay = null;
			}
		} catch (err: unknown) {
			if (requestId === heatmapRequestId) {
				heatmapError = formatAppError(err);
			}
		} finally {
			if (requestId === heatmapRequestId) {
				loadingHeatmap = false;
			}
		}
	}

	function stepYear(delta: number): void {
		const next = Math.min(MAX_YEAR, Math.max(MIN_YEAR, selectedYear + delta));
		if (next !== selectedYear) {
			selectedYear = next;
		}
	}

	function handleYearSelect(event: Event): void {
		const target = event.currentTarget;
		if (!(target instanceof HTMLSelectElement)) {
			return;
		}
		const parsed = Number.parseInt(target.value, 10);
		if (Number.isInteger(parsed) && parsed >= MIN_YEAR && parsed <= MAX_YEAR) {
			selectedYear = parsed;
		}
	}

	function toggleCourseSelection(courseId: number): void {
		if (selectedIdSet.has(courseId)) {
			selectedCourseIds = selectedCourseIds.filter((id) => id !== courseId);
		} else {
			selectedCourseIds = [...selectedCourseIds, courseId];
		}
	}

	function selectAllCourses(): void {
		selectedCourseIds = selectableCourses.map((course) => course.id);
	}

	function selectCompletedCourses(): void {
		selectedCourseIds = selectableCourses
			.filter((course) => normalizeCompletionPercent(course.completion_ratio) >= 99)
			.map((course) => course.id);
	}

	function clearCourseSelection(): void {
		selectedCourseIds = [];
	}

	async function handleGeneratePortfolio(): Promise<void> {
		if (!isTauri()) {
			portfolioError = 'Portfolio export requires the desktop SQLite runtime.';
			return;
		}

		exportingPortfolio = true;
		portfolioError = null;
		copiedMarkdown = false;

		try {
			portfolio = await exportPortfolioMarkdown([...selectedCourseIds]);
		} catch (err: unknown) {
			portfolioError = formatAppError(err);
		} finally {
			exportingPortfolio = false;
		}
	}

	async function handleCopyMarkdown(): Promise<void> {
		if (!portfolio?.markdown) {
			return;
		}
		try {
			await navigator.clipboard.writeText(portfolio.markdown);
			copiedMarkdown = true;
			if (copyResetTimer !== null) {
				clearTimeout(copyResetTimer);
			}
			copyResetTimer = setTimeout(() => {
				copiedMarkdown = false;
				copyResetTimer = null;
			}, 2000);
		} catch (err: unknown) {
			portfolioError = formatAppError(err);
		}
	}

	$effect(() => {
		void refreshTick;
		void loadHeatmap(selectedYear);
	});

	$effect(() => {
		return () => {
			if (copyResetTimer !== null) {
				clearTimeout(copyResetTimer);
			}
		};
	});
</script>

<section
	aria-label="Study analytics and portfolio exporter"
	class="fluent-surface-base flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden"
>
	<header
		class="fluent-bar flex shrink-0 flex-wrap items-center justify-between gap-3 px-5 py-3"
	>
		<div class="min-w-0">
			<h1 class="text-sm font-semibold tracking-tight text-[var(--text-primary)]">
				Study Analytics & Portfolio
			</h1>
			<p class="text-[11px] text-[var(--text-secondary)]">
				Second-accurate SQLite study telemetry, streak tracking, and Markdown CV export.
			</p>
		</div>

		<div class="flex items-center gap-1.5">
			<button
				type="button"
				onclick={() => stepYear(-1)}
				disabled={selectedYear <= MIN_YEAR || loadingHeatmap}
				aria-label="Previous year"
				class="flex h-7 w-7 items-center justify-center rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-elevated)] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
			>
				<ChevronLeft class="h-3.5 w-3.5" />
			</button>

			<select
				aria-label="Select analytics year"
				value={String(selectedYear)}
				onchange={handleYearSelect}
				class="h-7 rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-elevated)] px-2.5 text-xs font-medium tabular-nums text-[var(--text-primary)] outline-none focus:border-[var(--accent-primary)]"
			>
				{#each yearOptions as year (year)}
					<option value={String(year)} class="bg-[var(--surface-elevated)] text-[var(--text-primary)]">
						{year}
					</option>
				{/each}
			</select>

			<button
				type="button"
				onclick={() => stepYear(1)}
				disabled={selectedYear >= MAX_YEAR || loadingHeatmap}
				aria-label="Next year"
				class="flex h-7 w-7 items-center justify-center rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-elevated)] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
			>
				<ChevronRight class="h-3.5 w-3.5" />
			</button>

			<button
				type="button"
				onclick={() => void loadHeatmap(selectedYear)}
				disabled={loadingHeatmap}
				aria-label="Refresh study heatmap"
				title="Refresh analytics"
				class="inline-flex h-7 items-center gap-1.5 rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-elevated)] px-2.5 text-xs font-medium text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-hover)] disabled:opacity-50"
			>
				<RefreshCw class="h-3.5 w-3.5 {loadingHeatmap ? 'animate-spin' : ''}" />
				<span>Refresh</span>
			</button>
		</div>
	</header>

	<div class="min-h-0 flex-1 space-y-5 overflow-y-auto p-5">
		{#if heatmapError}
			<div
				role="alert"
				class="flex items-center justify-between gap-2 rounded-[8px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-3 py-2 text-xs text-[var(--status-danger)]"
			>
				<span>{heatmapError}</span>
				<button
					type="button"
					onclick={() => {
						heatmapError = null;
					}}
					aria-label="Dismiss heatmap error"
					class="rounded p-0.5 hover:bg-white/10"
				>
					<X class="h-3.5 w-3.5" />
				</button>
			</div>
		{/if}

		<div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
			<div class="fluent-card flex flex-col gap-1.5 p-3.5">
				<div class="flex items-center justify-between text-[11px] text-[var(--text-secondary)]">
					<span>Total Study Time ({selectedYear})</span>
					<Clock class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
				</div>
				<div class="font-mono text-lg font-semibold tabular-nums text-[var(--text-primary)]">
					{formatHms(heatmap?.total_watched_seconds ?? 0)}
				</div>
				<div class="text-[11px] text-[var(--text-muted)]">
					{totalHoursLabel} logged across {heatmap?.active_days ?? 0} active days
				</div>
			</div>

			<div class="fluent-card flex flex-col gap-1.5 p-3.5">
				<div class="flex items-center justify-between text-[11px] text-[var(--text-secondary)]">
					<span>Pomodoros Completed</span>
					<Timer class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
				</div>
				<div class="font-mono text-lg font-semibold tabular-nums text-[var(--text-primary)]">
					{heatmap?.total_pomodoros ?? 0}
				</div>
				<div class="text-[11px] text-[var(--text-muted)]">
					25-minute focus blocks persisted
				</div>
			</div>

			<div class="fluent-card flex flex-col gap-1.5 p-3.5">
				<div class="flex items-center justify-between text-[11px] text-[var(--text-secondary)]">
					<span>Current Streak</span>
					<Flame class="h-3.5 w-3.5 text-[var(--status-warning)]" />
				</div>
				<div class="font-mono text-lg font-semibold tabular-nums text-[var(--text-primary)]">
					{heatmap?.current_streak_days ?? 0}d
				</div>
				<div class="text-[11px] text-[var(--text-muted)]">
					Consecutive active study days
				</div>
			</div>

			<div class="fluent-card flex flex-col gap-1.5 p-3.5">
				<div class="flex items-center justify-between text-[11px] text-[var(--text-secondary)]">
					<span>Longest Streak</span>
					<Trophy class="h-3.5 w-3.5 text-[var(--status-success)]" />
				</div>
				<div class="font-mono text-lg font-semibold tabular-nums text-[var(--text-primary)]">
					{heatmap?.longest_streak_days ?? 0}d
				</div>
				<div class="text-[11px] text-[var(--text-muted)]">
					Best uninterrupted run in {selectedYear}
				</div>
			</div>
		</div>

		<section class="fluent-card flex flex-col gap-3 p-4" aria-label="Study activity heatmap">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<div class="flex items-center gap-2">
					<CalendarDays class="h-4 w-4 text-[var(--accent-primary)]" />
					<h2 class="text-xs font-semibold text-[var(--text-primary)]">
						Daily Study Heatmap ({selectedYear})
					</h2>
				</div>

				<div class="min-h-[20px] text-[11px] text-[var(--text-secondary)]">
					{#if hoveredDay}
						<span class="font-mono font-medium text-[var(--text-primary)]">
							{hoveredDay.day_iso}
						</span>
						<span class="mx-1.5 text-white/25">|</span>
						<span class="font-mono tabular-nums text-[var(--accent-primary)]">
							{formatHms(hoveredDay.watched_seconds)}
						</span>
						<span>watched</span>
						<span class="mx-1.5 text-white/25">|</span>
						<span class="tabular-nums text-[var(--text-primary)]">
							{hoveredDay.pomodoros_completed}
						</span>
						<span>{hoveredDay.pomodoros_completed === 1 ? 'pomodoro' : 'pomodoros'}</span>
					{:else}
						<span>Hover or focus any day cell for second-accurate totals</span>
					{/if}
				</div>
			</div>

			{#if loadingHeatmap && !heatmap}
				<div class="flex h-32 items-center justify-center text-xs text-[var(--text-secondary)]">
					Loading {selectedYear} study sessions...
				</div>
			{:else if heatmapColumns.length === 0}
				<div class="flex h-28 items-center justify-center text-xs text-[var(--text-secondary)]">
					No heatmap data loaded yet.
				</div>
			{:else}
				<div class="overflow-x-auto pb-1">
					<div class="inline-flex min-w-max flex-col gap-1.5">
						<div class="flex items-end gap-[3px] pl-7">
							{#each heatmapColumns as col (col.weekIndex)}
								<div class="w-[12px] text-[10px] leading-none text-[var(--text-muted)]">
									{col.monthLabel ?? ''}
								</div>
							{/each}
						</div>

						<div class="flex gap-1.5">
							<div
								class="grid w-6 shrink-0 grid-rows-7 gap-[3px] text-right text-[10px] leading-[12px] text-[var(--text-muted)]"
							>
								<span></span>
								<span>Mon</span>
								<span></span>
								<span>Wed</span>
								<span></span>
								<span>Fri</span>
								<span></span>
							</div>

							<div class="flex gap-[3px]" role="grid" aria-label="Study sessions by week">
								{#each heatmapColumns as col (col.weekIndex)}
									<div class="grid grid-rows-7 gap-[3px]" role="row">
										{#each col.cells as cell, dayIndex (`${col.weekIndex}-${dayIndex}`)}
											{#if cell}
												<button
													type="button"
													role="gridcell"
													onmouseenter={() => {
														hoveredDay = cell;
													}}
													onfocus={() => {
														hoveredDay = cell;
													}}
													onmouseleave={() => {
														if (hoveredDay?.day_iso === cell.day_iso) {
															hoveredDay = null;
														}
													}}
													aria-label="{cell.day_iso}: {formatHms(cell.watched_seconds)} watched, {cell.pomodoros_completed} pomodoros"
													title="{cell.day_iso} — {formatHms(cell.watched_seconds)} watched, {cell.pomodoros_completed} pomodoros"
													class="h-[12px] w-[12px] rounded-[2px] border transition-transform hover:scale-125 focus:scale-125 focus:ring-1 focus:ring-white/60 focus:outline-none {intensityClass(cell.intensity_level)}"
												></button>
											{:else}
												<span class="h-[12px] w-[12px]" aria-hidden="true"></span>
											{/if}
										{/each}
									</div>
								{/each}
							</div>
						</div>
					</div>
				</div>

				<div class="flex items-center justify-between pt-1 text-[11px] text-[var(--text-muted)]">
					<span>{heatmap?.days.length ?? 0} days tracked</span>
					<div class="flex items-center gap-1.5">
						<span>Less</span>
						{#each INTENSITY_CLASSES as cls, level (level)}
							<span
								title={INTENSITY_LEGEND_TOOLTIPS[level]}
								class="inline-block h-[11px] w-[11px] rounded-[2px] border {cls}"
							></span>
						{/each}
						<span>More</span>
					</div>
				</div>
			{/if}
		</section>

		<section
			class="fluent-card grid grid-cols-1 gap-4 p-4 lg:grid-cols-[minmax(0,1fr)_minmax(0,1.25fr)]"
			aria-label="CV and Portfolio Markdown Exporter"
		>
			<div class="flex min-w-0 flex-col gap-3">
				<div class="flex items-start justify-between gap-2">
					<div>
						<div class="flex items-center gap-1.5">
							<FileText class="h-4 w-4 text-[var(--accent-primary)]" />
							<h2 class="text-xs font-semibold text-[var(--text-primary)]">
								CV / Portfolio Markdown Exporter
							</h2>
						</div>
						<p class="mt-0.5 text-[11px] text-[var(--text-secondary)]">
							Select specific courses or leave empty to export all studied and completed coursework.
						</p>
					</div>
				</div>

				<div class="flex flex-wrap items-center gap-1.5">
					<button
						type="button"
						onclick={selectAllCourses}
						disabled={selectableCourses.length === 0}
						class="rounded-[5px] border border-[var(--border-subtle)] bg-white/[0.04] px-2 py-1 text-[11px] text-[var(--text-secondary)] transition-colors hover:bg-white/[0.08] hover:text-[var(--text-primary)] disabled:opacity-40"
					>
						Select All
					</button>
					<button
						type="button"
						onclick={selectCompletedCourses}
						disabled={selectableCourses.length === 0}
						class="rounded-[5px] border border-[var(--border-subtle)] bg-white/[0.04] px-2 py-1 text-[11px] text-[var(--text-secondary)] transition-colors hover:bg-white/[0.08] hover:text-[var(--text-primary)] disabled:opacity-40"
					>
						Completed Only
					</button>
					<button
						type="button"
						onclick={clearCourseSelection}
						disabled={selectedCourseIds.length === 0}
						class="rounded-[5px] border border-[var(--border-subtle)] bg-white/[0.04] px-2 py-1 text-[11px] text-[var(--text-secondary)] transition-colors hover:bg-white/[0.08] hover:text-[var(--text-primary)] disabled:opacity-40"
					>
						Clear ({selectedCourseIds.length})
					</button>
				</div>

				<div
					class="max-h-64 min-h-[140px] divide-y divide-[var(--border-subtle)] overflow-y-auto rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-base)]"
				>
					{#if selectableCourses.length === 0}
						<div class="flex h-36 items-center justify-center px-4 text-center text-xs text-[var(--text-secondary)]">
							No synced courses in SQLite yet. Sync a Udemy account from Library to export coursework.
						</div>
					{:else}
						{#each selectableCourses as course (course.id)}
							{@const checked = selectedIdSet.has(course.id)}
							{@const pct = normalizeCompletionPercent(course.completion_ratio)}
							<label
								class="flex cursor-pointer items-center gap-2.5 px-3 py-2 text-xs transition-colors hover:bg-white/[0.04]"
							>
								<input
									type="checkbox"
									{checked}
									onchange={() => toggleCourseSelection(course.id)}
									class="h-3.5 w-3.5 shrink-0 accent-[var(--accent-primary)]"
								/>
								<div class="min-w-0 flex-1">
									<div class="truncate font-medium text-[var(--text-primary)]">
										{course.title}
									</div>
									<div class="truncate text-[11px] text-[var(--text-muted)]">
										{#if course.instructor_name}
											{course.instructor_name} ·
										{/if}
										{course.completed_lectures}/{course.total_lectures} lectures
									</div>
								</div>
								<span
									class="shrink-0 rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums {pct >= 100
										? 'bg-[var(--status-success)]/15 text-[var(--status-success)]'
										: 'bg-white/[0.06] text-[var(--text-secondary)]'}"
								>
									{pct}%
								</span>
							</label>
						{/each}
					{/if}
				</div>

				<div class="flex items-center justify-between gap-2 pt-1">
					<span class="text-[11px] text-[var(--text-muted)]">
						{#if selectedCourseIds.length > 0}
							{selectedCourseIds.length} course(s) selected
						{:else}
							All studied/completed courses will be included
						{/if}
					</span>

					<button
						type="button"
						onclick={() => void handleGeneratePortfolio()}
						disabled={exportingPortfolio}
						class="fluent-btn-accent inline-flex h-8 items-center gap-1.5 rounded-[6px] px-3 text-xs font-semibold transition-colors disabled:opacity-50"
					>
						<FileText class="h-3.5 w-3.5" />
						<span>{exportingPortfolio ? 'Generating...' : 'Generate Markdown'}</span>
					</button>
				</div>

				{#if portfolioError}
					<div
						role="alert"
						class="rounded-[6px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-2.5 py-1.5 text-[11px] text-[var(--status-danger)]"
					>
						{portfolioError}
					</div>
				{/if}
			</div>

			<div class="flex min-w-0 flex-col gap-2.5">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div class="text-xs font-semibold text-[var(--text-primary)]">
						Live Markdown Preview
					</div>

					<button
						type="button"
						onclick={() => void handleCopyMarkdown()}
						disabled={!portfolio?.markdown}
						class="inline-flex h-7 items-center gap-1.5 rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-elevated-alt)] px-2.5 text-[11px] font-medium text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-hover)] disabled:opacity-40"
					>
						{#if copiedMarkdown}
							<Check class="h-3.5 w-3.5 text-[var(--status-success)]" />
							<span>Copied</span>
						{:else}
							<Copy class="h-3.5 w-3.5" />
							<span>Copy Markdown</span>
						{/if}
					</button>
				</div>

				{#if portfolio}
					<div
						class="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-3 py-1.5 text-[11px] text-[var(--text-secondary)]"
					>
						<span>
							Courses:
							<strong class="font-mono text-[var(--text-primary)]">
								{portfolio.courses_included}
							</strong>
						</span>
						<span>
							Watched:
							<strong class="font-mono text-[var(--accent-primary)]">
								{formatHms(portfolio.total_watched_seconds)}
							</strong>
						</span>
						<span>
							Completed Lectures:
							<strong class="font-mono text-[var(--text-primary)]">
								{portfolio.total_completed_lectures}
							</strong>
						</span>
						{#if portfolio.saved_path}
							<span class="truncate text-[var(--text-muted)]" title={portfolio.saved_path}>
								Saved: {portfolio.saved_path}
							</span>
						{/if}
					</div>

					<pre
						class="max-h-72 min-h-[200px] overflow-auto rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-base)] p-3 font-mono text-[11px] leading-relaxed whitespace-pre-wrap text-[var(--text-primary)] select-text"
					>{portfolio.markdown}</pre>
				{:else}
					<div
						class="flex min-h-[236px] flex-col items-center justify-center gap-2 rounded-[6px] border border-dashed border-[var(--border-subtle)] bg-[var(--surface-base)] p-6 text-center"
					>
						<FileText class="h-5 w-5 text-[var(--text-muted)]" />
						<p class="max-w-xs text-xs text-[var(--text-secondary)]">
							Click <strong class="text-[var(--text-primary)]">Generate Markdown</strong> to compile a
							CV-ready summary from your local courses, study sessions, and highlighted notes.
						</p>
					</div>
				{/if}
			</div>
		</section>
	</div>
</section>
