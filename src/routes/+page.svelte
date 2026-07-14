<script lang="ts">
	import { BookOpen, MonitorPlay, NotebookPen } from 'lucide-svelte';
</script>

<div class="flex h-screen w-screen flex-col overflow-hidden bg-[var(--surface-base)] text-[var(--text-primary)]">
	<header
		data-tauri-drag-region
		class="flex h-11 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] bg-[var(--surface-mica-fallback)] px-4 select-none"
	>
		<div class="flex items-center gap-2.5" data-tauri-drag-region>
			<span
				class="flex h-5 w-5 items-center justify-center rounded-[5px] bg-[var(--accent-primary)]/15 text-xs font-semibold text-[var(--accent-primary)]"
			>
				L
			</span>
			<span class="text-sm font-semibold tracking-tight text-[var(--text-primary)]">Lectra</span>
		</div>
		<span class="text-xs text-[var(--text-secondary)]">Workspace</span>
	</header>

	<main class="grid min-h-0 flex-1 grid-cols-[260px_minmax(0,1fr)_320px] divide-x divide-[var(--border-subtle)]">
		<aside class="flex min-h-0 flex-col bg-[var(--surface-mica-fallback)]">
			<div class="flex items-center gap-2 border-b border-[var(--border-subtle)] px-4 py-3 text-xs font-medium tracking-wide text-[var(--text-secondary)] uppercase">
				<BookOpen class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
				<span>Curriculum</span>
			</div>
			<div class="flex flex-1 flex-col items-center justify-center gap-2 px-5 text-center">
				<p class="text-sm font-medium text-[var(--text-primary)]">No course loaded</p>
				<p class="text-xs leading-relaxed text-[var(--text-secondary)]">
					Import or open a course to browse sections and lessons here.
				</p>
			</div>
		</aside>

		<section class="flex min-h-0 flex-col bg-[var(--surface-base)]">
			<div class="flex items-center gap-2 border-b border-[var(--border-subtle)] px-4 py-3 text-xs font-medium tracking-wide text-[var(--text-secondary)] uppercase">
				<MonitorPlay class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
				<span>Stage</span>
			</div>
			<div class="flex flex-1 flex-col items-center justify-center gap-3 p-8 text-center">
				<div class="flex h-12 w-12 items-center justify-center rounded-xl border border-[var(--border-subtle)] bg-[var(--surface-elevated)]">
					<MonitorPlay class="h-5 w-5 text-[var(--accent-primary)]" />
				</div>
				<div class="max-w-sm space-y-1">
					<h1 class="text-base font-semibold text-[var(--text-primary)]">Ready for your next lesson</h1>
					<p class="text-xs leading-relaxed text-[var(--text-secondary)]">
						Select a lesson once a course is available to start watching and coding along.
					</p>
				</div>
			</div>
		</section>

		<aside class="flex min-h-0 flex-col bg-[var(--surface-mica-fallback)]">
			<div class="flex items-center gap-2 border-b border-[var(--border-subtle)] px-4 py-3 text-xs font-medium tracking-wide text-[var(--text-secondary)] uppercase">
				<NotebookPen class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
				<span>Notes</span>
			</div>
			<div class="flex flex-1 flex-col items-center justify-center gap-2 px-5 text-center">
				<p class="text-sm font-medium text-[var(--text-primary)]">No active notes</p>
				<p class="text-xs leading-relaxed text-[var(--text-secondary)]">
					Timestamped notes and code snippets for the current lesson will appear here.
				</p>
			</div>
		</aside>
	</main>
</div>
