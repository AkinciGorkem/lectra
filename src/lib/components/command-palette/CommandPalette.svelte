<script lang="ts">
	import { isTauri } from '@tauri-apps/api/core';
	import { onDestroy, tick } from 'svelte';
	import {
		BookOpen,
		Clock,
		Code2,
		CornerDownLeft,
		FileText,
		Highlighter,
		LoaderCircle,
		Search,
		Sparkles,
		Subtitles,
		TriangleAlert,
		X
	} from 'lucide-svelte';
	import { searchLibrary } from '../../ipc';
	import { formatLectureDuration, libraryStore } from '../../state/library.svelte';
	import { overlayStore } from '../../state/overlay.svelte';
	import { playerStore } from '../../state/player.svelte';
	import { focusTrap } from '../common/focusTrap';
	import {
		formatAppError,
		type LogicalRect,
		type SearchMatchSource,
		type SearchMode,
		type SearchResultDto
	} from '../../types';

	interface CommandPaletteProps {
		open: boolean;
		onClose: () => void;
	}

	interface ModeOption {
		value: SearchMode;
		label: string;
		hint: string;
	}

	interface SnippetSegment {
		text: string;
		highlighted: boolean;
	}

	const OVERLAY_ID = 'command-palette';
	const SEARCH_DEBOUNCE_MS = 140;
	const DEFAULT_STAGE_RECT: LogicalRect = { x: 0, y: 0, width: 800, height: 450 };

	const MODE_OPTIONS: readonly ModeOption[] = [
		{ value: 'hybrid', label: 'Hybrid', hint: 'FTS5 + Model2Vec RRF' },
		{ value: 'semantic', label: 'Semantic', hint: 'Model2Vec embeddings' },
		{ value: 'lexical', label: 'FTS5', hint: 'Exact lexical index' }
	];

	const MATCH_SOURCE_META: Record<SearchMatchSource, { label: string; badgeClass: string }> = {
		hybrid: {
			label: 'Hybrid',
			badgeClass:
				'border-[var(--accent-primary)]/40 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
		},
		semantic: {
			label: 'Semantic',
			badgeClass: 'border-[#A78BFA]/35 bg-[#A78BFA]/12 text-[#C4B5FD]'
		},
		fts5: {
			label: 'FTS5',
			badgeClass: 'border-white/12 bg-white/[0.06] text-[var(--text-secondary)]'
		}
	};

	let { open, onClose }: CommandPaletteProps = $props();

	let query = $state('');
	let mode = $state<SearchMode>('hybrid');
	let results = $state<SearchResultDto[]>([]);
	let loading = $state(false);
	let errorMessage = $state<string | null>(null);
	let selectedIndex = $state(0);
	let inputEl = $state<HTMLInputElement | null>(null);
	let listEl = $state<HTMLUListElement | null>(null);

	let activeRequestId = 0;
	let debounceTimer: ReturnType<typeof setTimeout> | null = null;

	function clearDebounce(): void {
		if (debounceTimer !== null) {
			clearTimeout(debounceTimer);
			debounceTimer = null;
		}
	}

	function closePalette(): void {
		clearDebounce();
		overlayStore.closeOverlay(OVERLAY_ID);
		onClose();
	}

	function parseSnippetSegments(raw: string): SnippetSegment[] {
		const segments: SnippetSegment[] = [];
		const openTag = '<mark>';
		const closeTag = '</mark>';
		let cursor = 0;

		while (cursor < raw.length) {
			const openIdx = raw.indexOf(openTag, cursor);
			if (openIdx === -1) {
				segments.push({ text: raw.slice(cursor), highlighted: false });
				break;
			}
			if (openIdx > cursor) {
				segments.push({ text: raw.slice(cursor, openIdx), highlighted: false });
			}
			const contentStart = openIdx + openTag.length;
			const closeIdx = raw.indexOf(closeTag, contentStart);
			if (closeIdx === -1) {
				segments.push({ text: raw.slice(contentStart), highlighted: false });
				break;
			}
			if (closeIdx > contentStart) {
				segments.push({ text: raw.slice(contentStart, closeIdx), highlighted: true });
			}
			cursor = closeIdx + closeTag.length;
		}

		return segments;
	}

	function sourceTypeLabel(sourceType: string): string {
		switch (sourceType) {
			case 'subtitle':
				return 'Subtitle';
			case 'note':
				return 'Note';
			case 'highlight':
				return 'Highlight';
			case 'ocr_code':
				return 'OCR Code';
			case 'lecture_title':
				return 'Lecture';
			default:
				return sourceType;
		}
	}

	function sourceTypeIcon(sourceType: string): typeof Subtitles {
		switch (sourceType) {
			case 'subtitle':
				return Subtitles;
			case 'note':
				return FileText;
			case 'highlight':
				return Highlighter;
			case 'ocr_code':
				return Code2;
			default:
				return BookOpen;
		}
	}

	function matchBadgeMeta(source: string): { label: string; badgeClass: string } {
		if (source === 'hybrid' || source === 'semantic' || source === 'fts5') {
			return MATCH_SOURCE_META[source];
		}
		return MATCH_SOURCE_META.fts5;
	}

	function resultKey(result: SearchResultDto, index: number): string {
		return `${result.source_type}-${result.lecture_id}-${result.timestamp_ms}-${index}`;
	}

	function measureStageRect(): LogicalRect {
		const el = document.getElementById('player-stage-anchor');
		if (!el) {
			return DEFAULT_STAGE_RECT;
		}
		const bounds = el.getBoundingClientRect();
		if (bounds.width <= 0 || bounds.height <= 0) {
			return DEFAULT_STAGE_RECT;
		}
		return {
			x: bounds.left,
			y: bounds.top,
			width: bounds.width,
			height: bounds.height
		};
	}

	async function runSearch(searchQuery: string, searchMode: SearchMode): Promise<void> {
		const trimmed = searchQuery.trim();
		const requestId = ++activeRequestId;

		if (!trimmed) {
			results = [];
			loading = false;
			errorMessage = null;
			selectedIndex = 0;
			return;
		}

		if (!isTauri()) {
			results = [];
			loading = false;
			errorMessage = null;
			return;
		}

		loading = true;
		errorMessage = null;

		try {
			const hits = await searchLibrary(trimmed, searchMode);
			if (requestId !== activeRequestId) {
				return;
			}
			results = hits;
			selectedIndex = 0;
		} catch (err: unknown) {
			if (requestId !== activeRequestId) {
				return;
			}
			results = [];
			errorMessage = formatAppError(err);
		} finally {
			if (requestId === activeRequestId) {
				loading = false;
			}
		}
	}

	function scrollSelectedIntoView(): void {
		const container = listEl;
		if (!container) {
			return;
		}
		const activeItem = container.querySelector<HTMLElement>(`[data-result-index="${selectedIndex}"]`);
		activeItem?.scrollIntoView({ block: 'nearest' });
	}

	async function jumpToResult(result: SearchResultDto): Promise<void> {
		const targetSec = Math.max(0, result.timestamp_ms / 1000);
		closePalette();

		if (libraryStore.activeView !== 'workspace') {
			libraryStore.setView('workspace');
		}

		if (libraryStore.selectedCourseId !== result.course_id) {
			const matchedCourse = libraryStore.courses.find((course) => course.id === result.course_id);
			if (matchedCourse) {
				void libraryStore.selectCourse(matchedCourse.id, matchedCourse.account_id, true);
			}
		}

		await tick();

		if (playerStore.mounted?.lecture_id === result.lecture_id) {
			await playerStore.seekTo(targetSec);
			return;
		}

		const mounted = await playerStore.mountLecture(result.lecture_id, measureStageRect());
		if (mounted && targetSec > 0) {
			await playerStore.seekTo(targetSec);
		}
	}

	function handleWindowKeydown(event: KeyboardEvent): void {
		if (!open) {
			return;
		}

		if (event.key === 'ArrowDown') {
			event.preventDefault();
			if (results.length > 0) {
				selectedIndex = (selectedIndex + 1) % results.length;
				void tick().then(scrollSelectedIntoView);
			}
			return;
		}

		if (event.key === 'ArrowUp') {
			event.preventDefault();
			if (results.length > 0) {
				selectedIndex = (selectedIndex - 1 + results.length) % results.length;
				void tick().then(scrollSelectedIntoView);
			}
			return;
		}

		if (event.key === 'Enter') {
			const selected = results[selectedIndex];
			if (selected) {
				event.preventDefault();
				void jumpToResult(selected);
			}
		}
	}

	$effect(() => {
		if (open) {
			overlayStore.openOverlay(OVERLAY_ID);
			void tick().then(() => {
				inputEl?.focus();
				inputEl?.select();
			});
		} else {
			overlayStore.closeOverlay(OVERLAY_ID);
			clearDebounce();
		}
	});

	$effect(() => {
		const currentOpen = open;
		const currentQuery = query;
		const currentMode = mode;

		clearDebounce();
		if (!currentOpen) {
			return;
		}

		const trimmed = currentQuery.trim();
		if (!trimmed) {
			activeRequestId++;
			results = [];
			loading = false;
			errorMessage = null;
			selectedIndex = 0;
			return;
		}

		debounceTimer = setTimeout(() => {
			debounceTimer = null;
			void runSearch(trimmed, currentMode);
		}, SEARCH_DEBOUNCE_MS);

		return () => {
			clearDebounce();
		};
	});

	onDestroy(() => {
		clearDebounce();
		overlayStore.closeOverlay(OVERLAY_ID);
	});
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#if open}
	<div
		class="command-palette fixed inset-0 z-50 flex items-start justify-center bg-black/60 px-4 pt-[11vh] backdrop-blur-[2px]"
		role="presentation"
		onclick={(event) => {
			if (event.target === event.currentTarget) {
				closePalette();
			}
		}}
	>
		<div
			use:focusTrap={{ onEscape: closePalette }}
			role="dialog"
			aria-modal="true"
			aria-label="Command palette library search"
			class="fluent-flyout flex max-h-[72vh] w-full max-w-[660px] flex-col overflow-hidden text-[var(--text-primary)]"
		>
			<div class="flex shrink-0 items-center gap-2.5 border-b border-[var(--border-subtle)] bg-[var(--surface-base)]/80 px-3.5 py-2.5">
				{#if loading}
					<LoaderCircle class="h-4 w-4 shrink-0 animate-spin text-[var(--accent-primary)]" />
				{:else}
					<Search class="h-4 w-4 shrink-0 text-[var(--accent-primary)]" />
				{/if}

				<input
					bind:this={inputEl}
					type="text"
					bind:value={query}
					placeholder="Search subtitles, notes, OCR code, or concepts..."
					aria-label="Search library"
					autocomplete="off"
					spellcheck="false"
					class="min-w-0 flex-1 bg-transparent text-sm text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:outline-none"
				/>

				{#if query.length > 0}
					<button
						type="button"
						onclick={() => {
							query = '';
							inputEl?.focus();
						}}
						aria-label="Clear search query"
						class="rounded-[5px] p-1 text-[var(--text-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
					>
						<X class="h-3.5 w-3.5" />
					</button>
				{/if}

				<button
					type="button"
					onclick={closePalette}
					aria-label="Close command palette"
					class="rounded border border-white/10 bg-white/[0.06] px-1.5 py-0.5 font-sans text-[10px] leading-none text-[var(--text-secondary)] transition-colors hover:bg-white/[0.12] hover:text-[var(--text-primary)]"
				>
					Esc
				</button>
			</div>

			<div
				class="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[var(--surface-elevated)] px-3.5 py-2"
			>
				<div role="radiogroup" aria-label="Search mode" class="flex items-center gap-1.5">
					{#each MODE_OPTIONS as option (option.value)}
						{@const isSelected = mode === option.value}
						<button
							type="button"
							role="radio"
							aria-checked={isSelected}
							title={option.hint}
							onclick={() => {
								mode = option.value;
								inputEl?.focus();
							}}
							class="inline-flex h-6 items-center gap-1.5 rounded-full border px-2.5 text-[11px] font-medium transition-colors {isSelected
								? 'border-[var(--accent-primary)]/50 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
								: 'border-[var(--border-subtle)] bg-white/[0.03] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
						>
							{#if option.value !== 'lexical'}
								<Sparkles class="h-3 w-3" />
							{/if}
							<span>{option.label}</span>
						</button>
					{/each}
				</div>

				<span class="text-[11px] text-[var(--text-muted)]">
					{#if query.trim().length > 0 && !loading}
						{results.length} {results.length === 1 ? 'result' : 'results'}
					{:else}
						Local SQLite FTS5 &amp; Model2Vec
					{/if}
				</span>
			</div>

			{#if errorMessage}
				<div
					role="alert"
					class="flex shrink-0 items-center gap-2 border-b border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-3.5 py-2 text-xs text-[var(--status-danger)]"
				>
					<TriangleAlert class="h-3.5 w-3.5 shrink-0" />
					<span class="break-words">{errorMessage}</span>
				</div>
			{/if}

			<div class="min-h-0 flex-1 overflow-y-auto p-1.5">
				{#if query.trim().length === 0}
					<div class="flex flex-col items-center justify-center gap-2 px-6 py-10 text-center">
						<div class="flex h-10 w-10 items-center justify-center rounded-lg border border-[var(--border-subtle)] bg-[var(--surface-base)]">
							<Sparkles class="h-4 w-4 text-[var(--accent-primary)]" />
						</div>
						<p class="text-xs font-medium text-[var(--text-primary)]">
							Instant Hybrid Library Search
						</p>
						<p class="max-w-sm text-[11px] leading-relaxed text-[var(--text-secondary)]">
							Search across synced lectures, dual subtitles, anchored notes, and OCR snippets
							using SQLite FTS5 fused with offline Model2Vec static embeddings.
						</p>
					</div>
				{:else if results.length === 0 && !loading && !errorMessage}
					<div class="flex flex-col items-center justify-center gap-1.5 px-6 py-10 text-center">
						<p class="text-xs font-medium text-[var(--text-primary)]">No matches found</p>
						<p class="text-[11px] text-[var(--text-secondary)]">
							Try switching between Hybrid, Semantic, and FTS5 modes or broadening your query.
						</p>
					</div>
				{:else}
					<ul bind:this={listEl} role="listbox" aria-label="Search results" class="space-y-1">
						{#each results as result, idx (resultKey(result, idx))}
							{@const isActive = idx === selectedIndex}
							{@const SourceIcon = sourceTypeIcon(result.source_type)}
							{@const badge = matchBadgeMeta(result.match_source)}
							{@const timestampSec = Math.max(0, Math.floor(result.timestamp_ms / 1000))}
							{@const segments = parseSnippetSegments(result.snippet)}
							<li data-result-index={idx} role="option" aria-selected={isActive}>
								<button
									type="button"
									onmouseenter={() => {
										selectedIndex = idx;
									}}
									onclick={() => void jumpToResult(result)}
									class="flex w-full flex-col gap-1.5 rounded-[7px] border px-3 py-2.5 text-left transition-colors {isActive
										? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)]'
										: 'border-transparent bg-transparent hover:border-[var(--border-subtle)] hover:bg-[var(--surface-hover)]'}"
								>
									<div class="flex items-center justify-between gap-2">
										<div class="flex min-w-0 items-center gap-1.5 text-[11px]">
											<SourceIcon
												class="h-3.5 w-3.5 shrink-0 {isActive
													? 'text-[var(--accent-primary)]'
													: 'text-[var(--text-muted)]'}"
											/>
											<span class="truncate font-semibold text-[var(--text-primary)]">
												{result.lecture_title}
											</span>
											<span class="text-white/25">·</span>
											<span class="truncate text-[var(--text-secondary)]">
												{result.course_title}
											</span>
										</div>

										<div class="flex shrink-0 items-center gap-1.5">
											<span
												class="inline-flex items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-1.5 py-0.5 font-mono text-[10px] tabular-nums text-[var(--text-primary)]"
											>
												<Clock class="h-2.5 w-2.5 text-[var(--accent-primary)]" />
												{formatLectureDuration(timestampSec)}
											</span>

											<span
												class="rounded-[5px] border px-1.5 py-0.5 text-[10px] font-medium {badge.badgeClass}"
											>
												{badge.label}
											</span>
										</div>
									</div>

									<p class="line-clamp-2 text-xs leading-relaxed text-[var(--text-secondary)]">
										{#each segments as segment, segIdx (segIdx)}
											{#if segment.highlighted}
												<mark
													class="rounded bg-[var(--accent-primary)]/25 px-0.5 font-medium text-[var(--text-primary)]"
												>{segment.text}</mark>
											{:else}
												{segment.text}
											{/if}
										{/each}
									</p>

									<div class="flex items-center justify-between text-[10px] text-[var(--text-muted)]">
										<span>{sourceTypeLabel(result.source_type)}</span>
										<span class="tabular-nums">Score {result.score.toFixed(3)}</span>
									</div>
								</button>
							</li>
						{/each}
					</ul>
				{/if}
			</div>

			<footer
				class="flex shrink-0 items-center justify-between gap-3 border-t border-[var(--border-subtle)] bg-[var(--surface-base)]/75 px-3.5 py-2 text-[11px] text-[var(--text-muted)]"
			>
				<div class="flex items-center gap-3">
					<span class="inline-flex items-center gap-1">
						<kbd class="rounded border border-white/10 bg-white/[0.06] px-1 py-0.5 font-sans text-[10px]">
							↑↓
						</kbd>
						<span>Navigate</span>
					</span>
					<span class="inline-flex items-center gap-1">
						<kbd class="inline-flex items-center rounded border border-white/10 bg-white/[0.06] px-1 py-0.5 font-sans text-[10px]">
							<CornerDownLeft class="h-2.5 w-2.5" />
						</kbd>
						<span>Jump &amp; Seek</span>
					</span>
				</div>
				<span>100% offline · Zero cloud calls</span>
			</footer>
		</div>
	</div>
{/if}
