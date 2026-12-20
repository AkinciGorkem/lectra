<script lang="ts">
	import { onDestroy, untrack } from 'svelte';
	import {
		ArrowDown,
		ArrowUp,
		BookOpen,
		Clock,
		HardDrive,
		KeyRound,
		ListOrdered,
		Lock,
		RefreshCw,
		Search,
		Star,
		TriangleAlert,
		X
	} from 'lucide-svelte';
	import { accountsStore as defaultAccounts, type AccountsStore } from '../../state/accounts.svelte';
	import {
		formatCourseDuration,
		libraryStore as defaultLibrary,
		normalizeCompletionPercent,
		type LibraryStore
	} from '../../state/library.svelte';
	import type { CourseSortBy, CourseSummaryDto } from '../../types';

	interface SortOption {
		value: CourseSortBy;
		label: string;
	}

	interface VirtualRow {
		rowIndex: number;
		topPx: number;
		items: CourseSummaryDto[];
	}

	const SORT_OPTIONS: readonly SortOption[] = [
		{ value: 'last_accessed', label: 'Last Accessed' },
		{ value: 'roadmap_order', label: 'Roadmap Order' },
		{ value: 'title', label: 'Title (A–Z)' },
		{ value: 'rating_desc', label: 'Rating (High to Low)' },
		{ value: 'duration_asc', label: 'Duration (Shortest)' },
		{ value: 'duration_desc', label: 'Duration (Longest)' },
		{ value: 'completion_desc', label: 'Completion %' }
	];

	const MIN_CARD_WIDTH = 272;
	const GRID_GAP = 16;
	const GRID_PADDING_X = 20;
	const CARD_HEIGHT = 252;
	const ROW_STRIDE = CARD_HEIGHT + GRID_GAP;
	const OVERSCAN_ROWS = 2;
	const SEARCH_DEBOUNCE_MS = 150;

	let { accountsStore = defaultAccounts, libraryStore = defaultLibrary }: {
		accountsStore?: AccountsStore;
		libraryStore?: LibraryStore;
	} = $props();

	let viewportEl = $state<HTMLDivElement | null>(null);
	let viewportWidth = $state(960);
	let viewportHeight = $state(640);
	let scrollTop = $state(0);
	let searchInput = $state(untrack(() => libraryStore.filter.search ?? ''));
	let searchDebounceTimer: ReturnType<typeof setTimeout> | null = null;

	const courses = $derived(libraryStore.courses);
	const currentSort = $derived<CourseSortBy>(libraryStore.filter.sort_by ?? 'last_accessed');
	const drmOnly = $derived(Boolean(libraryStore.filter.drm_only));
	const offlineOnly = $derived(Boolean(libraryStore.filter.offline_only));
	const highRatedOnly = $derived((libraryStore.filter.min_rating ?? 0) >= 4.5);

	const columns = $derived.by(() => {
		const usableWidth = Math.max(MIN_CARD_WIDTH, viewportWidth - GRID_PADDING_X * 2);
		return Math.max(1, Math.floor((usableWidth + GRID_GAP) / (MIN_CARD_WIDTH + GRID_GAP)));
	});

	const totalRows = $derived(Math.ceil(courses.length / columns));
	const totalHeight = $derived(totalRows > 0 ? totalRows * ROW_STRIDE - GRID_GAP : 0);

	const startRow = $derived(Math.max(0, Math.floor(scrollTop / ROW_STRIDE) - OVERSCAN_ROWS));
	const endRow = $derived(
		Math.min(
			totalRows,
			Math.ceil((scrollTop + Math.max(viewportHeight, ROW_STRIDE)) / ROW_STRIDE) + OVERSCAN_ROWS
		)
	);

	const visibleRows = $derived.by<VirtualRow[]>(() => {
		const rows: VirtualRow[] = [];
		for (let rowIndex = startRow; rowIndex < endRow; rowIndex += 1) {
			const sliceStart = rowIndex * columns;
			const items = courses.slice(sliceStart, sliceStart + columns);
			if (items.length > 0) {
				rows.push({
					rowIndex,
					topPx: rowIndex * ROW_STRIDE,
					items
				});
			}
		}
		return rows;
	});

	$effect(() => {
		const el = viewportEl;
		if (!el) {
			return;
		}

		const updateDimensions = () => {
			viewportWidth = el.clientWidth;
			viewportHeight = el.clientHeight;
		};

		updateDimensions();
		const observer = new ResizeObserver(updateDimensions);
		observer.observe(el);

		return () => {
			observer.disconnect();
		};
	});

	$effect(() => {
		if (viewportEl && scrollTop > totalHeight) {
			viewportEl.scrollTop = 0;
			scrollTop = 0;
		}
	});

	function cancelSearchUpdate(): void {
		if (searchDebounceTimer !== null) {
			clearTimeout(searchDebounceTimer);
			searchDebounceTimer = null;
		}
	}

	onDestroy(cancelSearchUpdate);

	function handleViewportScroll(event: Event & { currentTarget: HTMLDivElement }): void {
		scrollTop = event.currentTarget.scrollTop;
	}

	function scheduleSearchUpdate(nextSearch: string): void {
		searchInput = nextSearch;
		cancelSearchUpdate();
		const accountId = libraryStore.filter.account_id;
		searchDebounceTimer = setTimeout(() => {
			searchDebounceTimer = null;
			if (libraryStore.filter.account_id === accountId) {
				libraryStore.setFilter({ search: nextSearch });
			}
		}, SEARCH_DEBOUNCE_MS);
	}

	function clearSearch(): void {
		cancelSearchUpdate();
		searchInput = '';
		libraryStore.setFilter({ search: '' });
	}

	function handleSortChange(event: Event & { currentTarget: HTMLSelectElement }): void {
		const matched = SORT_OPTIONS.find((opt) => opt.value === event.currentTarget.value);
		if (matched) {
			libraryStore.setFilter({ sort_by: matched.value });
		}
	}

	function handleOpenCourse(course: CourseSummaryDto): void {
		void libraryStore.selectCourse(course.id, course.account_id, true);
	}

	function handleMoveRoadmap(course: CourseSummaryDto, direction: 'up' | 'down'): void {
		void libraryStore.moveCourseInRoadmap(course.id, direction);
	}
</script>

<section
	aria-label="Course library"
	class="fluent-surface-base flex h-full min-h-0 min-w-0 flex-1 flex-col"
>
	<header
		class="flex shrink-0 flex-wrap items-center justify-between gap-2.5 border-b border-[var(--border-subtle)] bg-[var(--surface-elevated)]/55 px-5 py-3"
	>
		<div class="flex min-w-0 flex-1 flex-wrap items-center gap-2">
			<div class="relative min-w-[210px] max-w-sm flex-1">
				<Search
					class="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-[var(--text-muted)]"
				/>
				<input
					type="search"
					value={searchInput}
					oninput={(event) => {
						scheduleSearchUpdate(event.currentTarget.value);
					}}
					placeholder="Search courses or instructors..."
					aria-label="Search courses or instructors"
					class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[var(--surface-base)] pr-7 pl-8 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
				/>
				{#if searchInput.length > 0}
					<button
						type="button"
						onclick={clearSearch}
						aria-label="Clear search"
						class="absolute top-1/2 right-1.5 -translate-y-1/2 rounded p-0.5 text-[var(--text-muted)] hover:bg-white/10 hover:text-[var(--text-primary)]"
					>
						<X class="h-3.5 w-3.5" />
					</button>
				{/if}
			</div>

			<div class="flex flex-wrap items-center gap-1.5" role="group" aria-label="Course filters">
				<button
					type="button"
					aria-pressed={drmOnly}
					onclick={() => libraryStore.setFilter({ drm_only: !drmOnly })}
					class="inline-flex h-8 items-center gap-1.5 rounded-[6px] border px-2.5 text-xs font-medium transition-colors {drmOnly
						? 'border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] text-[var(--status-warning)]'
						: 'border-[var(--border-subtle)] bg-[var(--surface-base)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)]'}"
				>
					<Lock class="h-3.5 w-3.5" />
					<span>DRM</span>
				</button>

				<button
					type="button"
					aria-pressed={offlineOnly}
					onclick={() => libraryStore.setFilter({ offline_only: !offlineOnly })}
					class="inline-flex h-8 items-center gap-1.5 rounded-[6px] border px-2.5 text-xs font-medium transition-colors {offlineOnly
						? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
						: 'border-[var(--border-subtle)] bg-[var(--surface-base)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)]'}"
				>
					<HardDrive class="h-3.5 w-3.5" />
					<span>Offline</span>
				</button>

				<button
					type="button"
					aria-pressed={highRatedOnly}
					onclick={() =>
						libraryStore.setFilter({ min_rating: highRatedOnly ? null : 4.5 })}
					class="inline-flex h-8 items-center gap-1.5 rounded-[6px] border px-2.5 text-xs font-medium transition-colors {highRatedOnly
						? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
						: 'border-[var(--border-subtle)] bg-[var(--surface-base)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)]'}"
				>
					<Star class="h-3.5 w-3.5" />
					<span>4.5+</span>
				</button>
			</div>
		</div>

		<div class="flex shrink-0 items-center gap-2">
			<span class="text-xs tabular-nums text-[var(--text-secondary)]">
				{courses.length} {courses.length === 1 ? 'course' : 'courses'}
			</span>

			<label class="flex items-center gap-1.5 text-xs text-[var(--text-secondary)]">
				<span class="sr-only">Sort courses</span>
				<select
					value={currentSort}
					onchange={handleSortChange}
					class="h-8 rounded-[6px] border border-[var(--border-strong)] bg-[var(--surface-base)] px-2.5 text-xs text-[var(--text-primary)] focus:border-[var(--accent-primary)] focus:outline-none"
				>
					{#each SORT_OPTIONS as option (option.value)}
						<option value={option.value}>{option.label}</option>
					{/each}
				</select>
			</label>

			<button
				type="button"
				disabled={libraryStore.loadingCourses}
				onclick={() => void libraryStore.loadCourses()}
				aria-label="Refresh course library"
				title="Refresh library"
				class="inline-flex h-8 w-8 items-center justify-center rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-base)] text-[var(--text-secondary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-50"
			>
				<RefreshCw class="h-3.5 w-3.5 {libraryStore.loadingCourses ? 'animate-spin' : ''}" />
			</button>
		</div>
	</header>

	{#if libraryStore.errorMessage}
		<div
			role="alert"
			class="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-5 py-2 text-xs text-[var(--status-danger)]"
		>
			<div class="flex min-w-0 items-center gap-2">
				<TriangleAlert class="h-3.5 w-3.5 shrink-0" />
				<span class="truncate">{libraryStore.errorMessage}</span>
			</div>
			<button
				type="button"
				onclick={() => libraryStore.dismissError()}
				aria-label="Dismiss library error"
				class="rounded p-0.5 hover:bg-white/10"
			>
				<X class="h-3.5 w-3.5" />
			</button>
		</div>
	{/if}

	<div
		bind:this={viewportEl}
		onscroll={handleViewportScroll}
		class="min-h-0 flex-1 overflow-y-auto px-5 py-4"
	>
		{#if libraryStore.loadingCourses && courses.length === 0}
			<div class="flex h-full items-center justify-center text-xs text-[var(--text-secondary)]">
				Loading courses from SQLite...
			</div>
		{:else if courses.length === 0}
			<div class="flex h-full flex-col items-center justify-center gap-2.5 text-center">
				<div class="fluent-card flex h-12 w-12 items-center justify-center rounded-xl">
					<BookOpen class="h-5 w-5 text-[var(--accent-primary)]" />
				</div>
				<div class="max-w-sm space-y-1">
					<h2 class="text-sm font-semibold text-[var(--text-primary)]">
						{#if searchInput || drmOnly || offlineOnly || highRatedOnly}
							No courses match your filters
						{:else}
							Your course library is empty
						{/if}
					</h2>
					<p class="text-xs leading-relaxed text-[var(--text-secondary)]">
						{#if searchInput || drmOnly || offlineOnly || highRatedOnly}
							Try clearing your search query or toggling off active filter pills.
						{:else if accountsStore.activeAccount}
							Click Sync Now in the account bar to pull courses from
							{accountsStore.activeAccount.portal_subdomain}.udemy.com.
						{:else}
							Connect a Udemy account above to sync your courses locally.
						{/if}
					</p>
				</div>
				{#if searchInput || drmOnly || offlineOnly || highRatedOnly}
					<button
						type="button"
						onclick={() => {
							cancelSearchUpdate();
							searchInput = '';
							libraryStore.setFilter({
								search: '',
								drm_only: false,
								offline_only: false,
								min_rating: null
							});
						}}
						class="rounded-[6px] border border-[var(--border-strong)] bg-[var(--surface-elevated)] px-3 py-1.5 text-xs font-medium text-[var(--text-primary)] hover:bg-[var(--surface-hover)]"
					>
						Clear Filters
					</button>
				{/if}
			</div>
		{:else}
			<div class="relative w-full" style="height: {totalHeight}px">
				{#each visibleRows as row (row.rowIndex)}
					<div
						class="absolute right-0 left-0 grid"
						style="transform: translateY({row.topPx}px); grid-template-columns: repeat({columns}, minmax(0, 1fr)); gap: {GRID_GAP}px;"
					>
						{#each row.items as course (`${course.account_id}:${course.id}`)}
							{@const completionPercent = normalizeCompletionPercent(course.completion_ratio)}
							{@const isSelected =
								libraryStore.selectedCourseId === course.id &&
								libraryStore.selectedAccountId === course.account_id}
							<article
								style="height: {CARD_HEIGHT}px"
								class="fluent-card group flex flex-col overflow-hidden transition-colors {isSelected
									? 'border-[var(--accent-primary)]/70 ring-1 ring-[var(--accent-primary)]/35'
									: 'hover:border-[var(--border-strong)]'}"
							>
								<button
									type="button"
									onclick={() => handleOpenCourse(course)}
									class="flex min-h-0 flex-1 flex-col text-left focus:outline-none"
								>
									<div
										class="relative h-[108px] w-full shrink-0 overflow-hidden border-b border-[var(--border-subtle)] bg-gradient-to-br from-[#2a3340] via-[#242830] to-[#1d1f24]"
									>
										{#if course.thumbnail_url}
											<img
												src={course.thumbnail_url}
												alt=""
												loading="lazy"
												class="h-full w-full object-cover transition-transform duration-300 group-hover:scale-[1.03]"
											/>
										{:else}
											<div class="flex h-full w-full items-center justify-center opacity-35">
												<BookOpen class="h-8 w-8 text-[var(--accent-primary)]" />
											</div>
										{/if}

										<div class="absolute top-2 left-2 flex flex-wrap items-center gap-1">
											{#if course.roadmap_order !== null}
												<span
													title="Roadmap position #{course.roadmap_order}"
													class="inline-flex items-center gap-0.5 rounded bg-black/75 px-1.5 py-0.5 text-[10px] font-semibold tabular-nums text-[var(--accent-primary)] backdrop-blur-xs"
												>
													<ListOrdered class="h-2.5 w-2.5" />
													#{course.roadmap_order}
												</span>
											{/if}
											{#if course.local_vault_encrypted}
												<span
													title="Local AES-256 encrypted vault"
													class="inline-flex items-center gap-0.5 rounded bg-black/75 px-1.5 py-0.5 text-[10px] font-medium text-[var(--status-success)] backdrop-blur-xs"
												>
													<KeyRound class="h-2.5 w-2.5" />
													Vault
												</span>
											{/if}
										</div>

										{#if !course.is_listed}
											<span class="absolute bottom-2 left-2 rounded bg-black/75 px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)]">
												No longer listed
											</span>
										{/if}

										<div class="absolute top-2 right-2 flex items-center gap-1">
											{#if course.missing_files_count > 0}
												<span
													title="{course.missing_files_count} missing offline files"
													class="inline-flex items-center gap-0.5 rounded border border-[var(--status-danger-border)] bg-black/80 px-1.5 py-0.5 text-[10px] font-semibold text-[var(--status-danger)]"
												>
													<TriangleAlert class="h-2.5 w-2.5" />
													{course.missing_files_count}
												</span>
											{/if}
											{#if course.is_drm_flagged}
												<span
													title="Contains DRM-protected lectures"
													class="inline-flex items-center gap-0.5 rounded border border-[var(--status-warning-border)] bg-black/80 px-1.5 py-0.5 text-[10px] font-medium text-[var(--status-warning)]"
												>
													<Lock class="h-2.5 w-2.5" />
													DRM
												</span>
											{/if}
											{#if course.offline_lectures > 0}
												<span
													title="{course.offline_lectures} lectures available offline"
													class="inline-flex items-center gap-0.5 rounded border border-[var(--accent-primary)]/40 bg-black/80 px-1.5 py-0.5 text-[10px] font-medium tabular-nums text-[var(--accent-primary)]"
												>
													<HardDrive class="h-2.5 w-2.5" />
													{course.offline_lectures}
												</span>
											{/if}
										</div>
									</div>

									<div class="flex min-h-0 flex-1 flex-col justify-between px-3 pt-2.5 pb-2">
										<div class="space-y-0.5">
											<h3
												class="line-clamp-2 text-xs font-semibold leading-snug text-[var(--text-primary)] group-hover:text-[var(--accent-primary)]"
											>
												{course.title}
											</h3>
											<p class="truncate text-[11px] text-[var(--text-muted)]">
												{course.instructor_name ?? 'Udemy Instructor'}
											</p>
										</div>

										<div class="space-y-1.5">
											<div class="flex items-center justify-between gap-2 text-[11px] text-[var(--text-secondary)]">
												<span class="inline-flex items-center gap-1 tabular-nums">
													<Star class="h-3 w-3 fill-[var(--status-warning)] text-[var(--status-warning)]" />
													{course.avg_rating > 0 ? course.avg_rating.toFixed(1) : '—'}
												</span>
												<span class="inline-flex items-center gap-1 tabular-nums">
													<Clock class="h-3 w-3 text-[var(--text-muted)]" />
													{formatCourseDuration(course.total_duration_sec)}
												</span>
												<span class="tabular-nums text-[var(--text-muted)]">
													{course.completed_lectures}/{course.total_lectures}
												</span>
											</div>

											<div class="flex items-center gap-2">
												<div class="h-1 flex-1 overflow-hidden rounded-full bg-white/[0.08]">
													<div
														class="h-full rounded-full {completionPercent === 100
															? 'bg-[var(--status-success)]'
															: 'bg-[var(--accent-primary)]'}"
														style="width: {completionPercent}%"
													></div>
												</div>
												<span class="w-8 text-right text-[10px] font-medium tabular-nums text-[var(--text-secondary)]">
													{completionPercent}%
												</span>
											</div>
										</div>
									</div>
								</button>

								<footer
									class="flex h-8 shrink-0 items-center justify-between border-t border-[var(--border-subtle)] bg-white/[0.02] px-2.5"
								>
									<span class="text-[10px] text-[var(--text-muted)]">
										{course.roadmap_order !== null
											? `Roadmap #${course.roadmap_order}`
											: 'Unranked'}
									</span>

									<div class="flex items-center gap-1">
										<button
											type="button"
											disabled={libraryStore.mutating}
											onclick={() => handleMoveRoadmap(course, 'up')}
											aria-label="Move {course.title} up in roadmap"
											title="Move up in roadmap"
											class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
										>
											<ArrowUp class="h-3 w-3" />
										</button>
										<button
											type="button"
											disabled={libraryStore.mutating}
											onclick={() => handleMoveRoadmap(course, 'down')}
											aria-label="Move {course.title} down in roadmap"
											title="Move down in roadmap"
											class="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
										>
											<ArrowDown class="h-3 w-3" />
										</button>
									</div>
								</footer>
							</article>
						{/each}
					</div>
				{/each}
			</div>
		{/if}
	</div>
</section>
