<script lang="ts">
	import { SvelteSet } from 'svelte/reactivity';
	import {
		BookOpen,
		CheckCircle2,
		ChevronDown,
		ChevronRight,
		Circle,
		Code2,
		Eye,
		EyeOff,
		FileText,
		HardDrive,
		HelpCircle,
		LayoutGrid,
		Lock,
		Play,
		RotateCcw,
		Scissors,
		TriangleAlert,
		X
	} from 'lucide-svelte';
	import { accountsStore } from '../../state/accounts.svelte';
	import { downloadsStore } from '../../state/downloads.svelte';
	import {
		formatLectureDuration,
		libraryStore,
		normalizeCompletionPercent
	} from '../../state/library.svelte';
	import { playerStore } from '../../state/player.svelte';
	import type { LectureAssetType, LectureRowDto, LogicalRect } from '../../types';

	const DEFAULT_STAGE_RECT: LogicalRect = { x: 0, y: 0, width: 800, height: 450 };

	let collapsedSectionIds = new SvelteSet<number>();
	let confirmingReset = $state(false);

	const curriculum = $derived(libraryStore.curriculum);
	const course = $derived(curriculum?.course ?? null);
	const completionPercent = $derived(
		course ? normalizeCompletionPercent(course.completion_ratio) : 0
	);
	const mountedLectureId = $derived(playerStore.mounted?.lecture_id ?? null);

	const prunedSectionCount = $derived(
		curriculum ? curriculum.sections.filter((section) => section.is_pruned).length : 0
	);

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

	function toggleSectionCollapsed(sectionId: number): void {
		if (collapsedSectionIds.has(sectionId)) {
			collapsedSectionIds.delete(sectionId);
		} else {
			collapsedSectionIds.add(sectionId);
		}
	}

	function assetIcon(assetType: LectureAssetType): typeof Play {
		switch (assetType) {
			case 'Video':
				return Play;
			case 'Article':
				return FileText;
			case 'Quiz':
				return HelpCircle;
			case 'CodingExercise':
				return Code2;
		}
	}

	function handleMountLecture(lecture: LectureRowDto): void {
		void playerStore.mountLecture(lecture.id, measureStageRect());
	}

	async function handleResetProgress(): Promise<void> {
		if (!course) {
			return;
		}
		confirmingReset = false;
		await libraryStore.resetProgress(course.id, course.account_id);
	}
</script>

{#snippet unlistedBadge()}
	<span class="inline-flex rounded border border-[var(--border-subtle)] px-1 py-px text-[10px] text-[var(--text-secondary)]">
		No longer listed
	</span>
{/snippet}

<aside
	aria-label="Course curriculum"
	class="flex h-full min-h-0 w-[280px] shrink-0 flex-col border-r border-[var(--border-subtle)] bg-transparent"
>
	<div
		class="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--border-subtle)] px-3 py-2.5"
	>
		<div
			class="flex min-w-0 items-center gap-2 text-xs font-medium tracking-wide text-[var(--text-secondary)] uppercase"
		>
			<BookOpen class="h-3.5 w-3.5 shrink-0 text-[var(--accent-primary)]" />
			<span class="truncate">Curriculum</span>
		</div>

		<button
			type="button"
			onclick={() => {
				libraryStore.setView('library');
				if (libraryStore.courses.length === 0) {
					void libraryStore.loadCourses();
				}
			}}
			class="inline-flex items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-white/[0.04] px-2 py-0.5 text-[11px] font-medium text-[var(--text-secondary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
		>
			<LayoutGrid class="h-3 w-3" />
			<span>Library</span>
		</button>
	</div>

	{#if libraryStore.errorMessage}
		<div
			role="alert"
			class="flex shrink-0 items-start justify-between gap-2 border-b border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-3 py-2 text-[11px] text-[var(--status-danger)]"
		>
			<span class="break-words">{libraryStore.errorMessage}</span>
			<button
				type="button"
				onclick={() => libraryStore.dismissError()}
				aria-label="Dismiss error"
				class="rounded p-0.5 hover:bg-white/10"
			>
				<X class="h-3 w-3" />
			</button>
		</div>
	{/if}

	{#if libraryStore.loadingCurriculum && !curriculum}
		<div class="flex flex-1 items-center justify-center px-4 text-xs text-[var(--text-secondary)]">
			Loading curriculum...
		</div>
	{:else if course && curriculum}
		<div class="shrink-0 space-y-2.5 border-b border-[var(--border-subtle)] bg-white/[0.02] px-3 py-3">
			<div class="space-y-0.5">
				<h2 class="line-clamp-2 text-xs font-semibold leading-snug text-[var(--text-primary)]">
					{course.title}
				</h2>
				{#if course.instructor_name}
					<p class="truncate text-[11px] text-[var(--text-muted)]">
						{course.instructor_name}
					</p>
				{/if}
				{#if !course.is_listed}
					{@render unlistedBadge()}
				{/if}
			</div>

			<div class="space-y-1">
				<div class="flex items-center justify-between text-[11px]">
					<span class="font-medium text-[var(--text-secondary)]">
						{completionPercent}% complete
					</span>
					<span class="tabular-nums text-[var(--text-muted)]">
						{course.completed_lectures}/{course.total_lectures}
						{#if prunedSectionCount > 0}
							· {prunedSectionCount} pruned
						{/if}
					</span>
				</div>
				<div class="h-1.5 w-full overflow-hidden rounded-full bg-white/[0.08]">
					<div
						class="h-full rounded-full transition-all duration-200 {completionPercent === 100
							? 'bg-[var(--status-success)]'
							: 'bg-[var(--accent-primary)]'}"
						style="width: {completionPercent}%"
					></div>
				</div>
			</div>

			{#if course.missing_files_count > 0}
				<button
					type="button"
					onclick={() => downloadsStore.openDrawer()}
					class="flex w-full items-center justify-between gap-2 rounded-[6px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-2.5 py-1.5 text-left text-[11px] text-[var(--status-danger)] transition-colors hover:bg-[var(--status-danger-bg)]/80"
				>
					<span class="flex items-center gap-1.5 font-medium">
						<TriangleAlert class="h-3.5 w-3.5 shrink-0" />
						<span>
							{course.missing_files_count} missing offline
							{course.missing_files_count === 1 ? 'file' : 'files'}
						</span>
					</span>
					<span class="shrink-0 underline">Audit</span>
				</button>
			{/if}

			<div class="flex items-center justify-between gap-2 pt-0.5">
				<div class="flex items-center gap-1.5 text-[10px] text-[var(--text-muted)]">
					{#if course.is_drm_flagged}
						<span
							class="inline-flex items-center gap-1 rounded border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] px-1.5 py-0.5 text-[var(--status-warning)]"
						>
							<Lock class="h-2.5 w-2.5" />
							DRM
						</span>
					{/if}
					{#if course.offline_lectures > 0}
						<span
							class="inline-flex items-center gap-1 rounded border border-[var(--accent-primary)]/35 bg-[var(--accent-subtle)] px-1.5 py-0.5 text-[var(--accent-primary)]"
						>
							<HardDrive class="h-2.5 w-2.5" />
							{course.offline_lectures} offline
						</span>
					{/if}
				</div>

				{#if confirmingReset}
					<div class="flex items-center gap-1 text-[11px]">
						<button
							type="button"
							disabled={libraryStore.mutating}
							onclick={() => void handleResetProgress()}
							class="rounded bg-[var(--status-danger-bg)] px-1.5 py-0.5 font-medium text-[var(--status-danger)] hover:bg-[var(--status-danger-bg)]/80 disabled:opacity-50"
						>
							Reset
						</button>
						<button
							type="button"
							onclick={() => {
								confirmingReset = false;
							}}
							class="rounded px-1.5 py-0.5 text-[var(--text-secondary)] hover:bg-white/10"
						>
							Cancel
						</button>
					</div>
				{:else}
					<button
						type="button"
						disabled={libraryStore.mutating}
						onclick={() => {
							confirmingReset = true;
						}}
						title="Reset course watch progress"
						class="inline-flex items-center gap-1 rounded-[5px] px-1.5 py-0.5 text-[11px] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-45"
					>
						<RotateCcw class="h-3 w-3" />
						<span>Reset</span>
					</button>
				{/if}
			</div>
		</div>

		<div class="min-h-0 flex-1 overflow-y-auto py-1">
			{#if curriculum.sections.length === 0}
				<div class="px-4 py-8 text-center text-xs text-[var(--text-secondary)]">
					No sections synced for this course yet.
				</div>
			{:else}
				{#each curriculum.sections as section (section.id)}
					{@const isCollapsed = collapsedSectionIds.has(section.id)}
					{@const sectionCompleted = section.lectures.filter((l) => l.is_completed).length}
					<div class="border-b border-[var(--border-subtle)]/70 last:border-b-0">
						<div
							class="flex items-start gap-1 px-2 py-2 transition-colors hover:bg-white/[0.03] {section.is_pruned
								? 'opacity-55'
								: ''}"
						>
							<button
								type="button"
								onclick={() => toggleSectionCollapsed(section.id)}
								aria-expanded={!isCollapsed}
								class="flex min-w-0 flex-1 items-start gap-1.5 text-left"
							>
								{#if isCollapsed}
									<ChevronRight class="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
								{:else}
									<ChevronDown class="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
								{/if}
								<div class="min-w-0 flex-1">
									<p
										class="text-xs font-medium leading-snug text-[var(--text-primary)] {section.is_pruned
											? 'line-through text-[var(--text-muted)]'
											: ''}"
									>
										{section.object_index}. {section.title}
									</p>
									<p class="mt-0.5 text-[10px] tabular-nums text-[var(--text-muted)]">
										{sectionCompleted}/{section.lectures.length} lectures
										{#if section.is_pruned}
											· Pruned
										{/if}
									</p>
									{#if !section.is_listed}
										{@render unlistedBadge()}
									{/if}
								</div>
							</button>

							<button
								type="button"
								disabled={libraryStore.mutating}
								onclick={() => void libraryStore.togglePruneSection(section.id, !section.is_pruned)}
								aria-pressed={section.is_pruned}
								aria-label={section.is_pruned
									? `Restore section ${section.title}`
									: `Prune section ${section.title}`}
								title={section.is_pruned
									? 'Restore section into completion %'
									: 'Prune section from completion %'}
								class="mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-[5px] transition-colors {section.is_pruned
									? 'bg-[var(--accent-subtle)] text-[var(--accent-primary)] hover:bg-[var(--accent-primary)]/25'
									: 'text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
							>
								{#if section.is_pruned}
									<Eye class="h-3.5 w-3.5" />
								{:else}
									<Scissors class="h-3 w-3" />
								{/if}
							</button>
						</div>

						{#if !isCollapsed}
							<ul class="space-y-0.5 pb-1.5 {section.is_pruned ? 'opacity-50' : ''}">
								{#each section.lectures as lecture (lecture.id)}
									{@const isMounted = mountedLectureId === lecture.id}
									{@const AssetIcon = assetIcon(lecture.asset_type)}
									{@const isMissing = lecture.offline_status === 'missing_files'}
									{@const isOfflineComplete = lecture.offline_status === 'complete'}
									<li>
										<button
											type="button"
											onclick={() => handleMountLecture(lecture)}
											class="group flex w-full items-start gap-2 px-3 py-1.5 text-left transition-colors {isMounted
												? 'bg-[var(--accent-subtle)] text-[var(--text-primary)]'
												: 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
										>
											<span class="mt-0.5 shrink-0">
												{#if lecture.is_completed}
													<CheckCircle2 class="h-3.5 w-3.5 text-[var(--status-success)]" />
												{:else if isMounted}
													<Play class="h-3.5 w-3.5 fill-[var(--accent-primary)] text-[var(--accent-primary)]" />
												{:else}
													<Circle class="h-3.5 w-3.5 text-[var(--text-muted)]" />
												{/if}
											</span>

											<div class="min-w-0 flex-1">
												<p
													class="line-clamp-2 text-xs leading-snug {isMounted
														? 'font-medium text-[var(--text-primary)]'
														: ''} {section.is_pruned ? 'line-through' : ''}"
												>
													{lecture.object_index}. {lecture.title}
												</p>

												<div class="mt-1 flex flex-wrap items-center gap-1.5 text-[10px] text-[var(--text-muted)]">
													<span class="inline-flex items-center gap-0.5 tabular-nums">
														<AssetIcon class="h-2.5 w-2.5" />
														{formatLectureDuration(lecture.duration_sec)}
													</span>

													{#if !lecture.is_listed}
														{@render unlistedBadge()}
													{/if}

													{#if lecture.last_position_sec > 0 && !lecture.is_completed}
														<span class="tabular-nums text-[var(--accent-primary)]">
															@ {formatLectureDuration(lecture.last_position_sec)}
														</span>
													{/if}

													{#if isMissing}
														<span
															title="Offline video file missing on disk"
															class="inline-flex items-center gap-0.5 rounded border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-1 py-px text-[9px] font-medium text-[var(--status-danger)]"
														>
															<TriangleAlert class="h-2.5 w-2.5" />
															Missing
														</span>
													{:else if lecture.is_drm_protected}
														<span
															title="DRM-protected live stream"
															class="inline-flex items-center gap-0.5 rounded border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] px-1 py-px text-[9px] font-medium text-[var(--status-warning)]"
														>
															<Lock class="h-2.5 w-2.5" />
															DRM
														</span>
													{:else if isOfflineComplete}
														<span
															title="Available offline"
															class="inline-flex items-center gap-0.5 rounded border border-[var(--accent-primary)]/30 bg-[var(--accent-subtle)] px-1 py-px text-[9px] font-medium text-[var(--accent-primary)]"
														>
															<HardDrive class="h-2.5 w-2.5" />
															Offline
														</span>
													{/if}
												</div>
											</div>
										</button>
									</li>
								{/each}
							</ul>
						{/if}
					</div>
				{/each}
			{/if}
		</div>
	{:else}
		<div class="flex flex-1 flex-col items-center justify-center gap-3 px-5 text-center">
			<div class="fluent-card flex h-10 w-10 items-center justify-center rounded-lg">
				<EyeOff class="h-4 w-4 text-[var(--text-muted)]" />
			</div>
			<div class="space-y-1">
				<p class="text-sm font-medium text-[var(--text-primary)]">No course selected</p>
				<p class="text-xs leading-relaxed text-[var(--text-secondary)]">
					{#if libraryStore.courses.length > 0}
						Choose one of your {libraryStore.courses.length} synced courses from the Library to
						browse sections and start watching.
					{:else if accountsStore.activeAccount}
						Sync {accountsStore.activeAccount.label} ({accountsStore.activeAccount.portal_subdomain}.udemy.com)
						to pull courses and curriculum into SQLite.
					{:else}
						Connect a Udemy account above to sync your library and browse lessons here.
					{/if}
				</p>
			</div>
			<button
				type="button"
				onclick={() => {
					libraryStore.setView('library');
					void libraryStore.loadCourses();
				}}
				class="fluent-btn-accent inline-flex h-7 items-center gap-1.5 rounded-[6px] px-3 text-xs font-semibold transition-colors"
			>
				<LayoutGrid class="h-3.5 w-3.5" />
				<span>Browse Library</span>
			</button>
		</div>
	{/if}
</aside>
