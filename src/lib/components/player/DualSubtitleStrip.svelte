<script lang="ts">
	import { Captions, ChevronDown } from 'lucide-svelte';

	interface DualSubtitleStripProps {
		primaryText: string | null;
		secondaryText: string | null;
		primaryLang?: string;
		secondaryLang?: string;
		visible?: boolean;
		onToggleVisible?: () => void;
	}

	let {
		primaryText,
		secondaryText,
		primaryLang = 'EN',
		secondaryLang,
		visible = true,
		onToggleVisible
	}: DualSubtitleStripProps = $props();

	const cleanPrimary = $derived(primaryText?.trim() || null);
	const cleanSecondary = $derived(secondaryText?.trim() || null);
	const primaryBadge = $derived(primaryLang.trim().toUpperCase() || 'CC');
	const secondaryBadge = $derived(secondaryLang?.trim().toUpperCase() || null);
</script>

{#if visible}
	<section
		aria-label="Dual subtitles"
		aria-live="polite"
		class="flex min-h-[68px] shrink-0 items-center justify-between gap-3 border-t border-[var(--border-subtle)] bg-[var(--surface-mica-fallback)] px-4 py-2"
	>
		{#if cleanPrimary || cleanSecondary}
			<div class="flex min-w-0 flex-1 flex-col justify-center gap-1 select-text">
				{#if cleanPrimary}
					<div class="flex min-w-0 items-baseline gap-2">
						<span
							class="inline-flex shrink-0 items-center rounded border border-[var(--border-subtle)] bg-[var(--surface-base)] px-1.5 py-0.5 font-mono text-[10px] font-semibold tracking-wider text-[var(--text-secondary)]"
						>
							{primaryBadge}
						</span>
						<p class="min-w-0 break-words text-[13px] leading-snug font-medium text-[var(--text-primary)]">
							{cleanPrimary}
						</p>
					</div>
				{/if}

				{#if cleanSecondary}
					<div class="flex min-w-0 items-baseline gap-2">
						<span
							class="inline-flex shrink-0 items-center rounded border border-[var(--accent-primary)]/30 bg-[var(--accent-subtle)] px-1.5 py-0.5 font-mono text-[10px] font-semibold tracking-wider text-[var(--accent-primary)]"
						>
							{secondaryBadge ?? 'ALT'}
						</span>
						<p class="min-w-0 break-words text-xs leading-snug text-[var(--text-secondary)]">
							{cleanSecondary}
						</p>
					</div>
				{/if}
			</div>
		{:else}
			<div class="flex min-w-0 flex-1 items-center gap-2 text-xs text-[var(--text-muted)]">
				<Captions class="h-3.5 w-3.5 shrink-0 opacity-75" />
				<span
					class="inline-flex shrink-0 items-center rounded border border-[var(--border-subtle)] bg-[var(--surface-base)] px-1.5 py-0.5 font-mono text-[10px] font-semibold tracking-wider text-[var(--text-secondary)]"
				>
					{primaryBadge}
				</span>
				{#if secondaryBadge}
					<span
						class="inline-flex shrink-0 items-center rounded border border-[var(--accent-primary)]/30 bg-[var(--accent-subtle)] px-1.5 py-0.5 font-mono text-[10px] font-semibold tracking-wider text-[var(--accent-primary)]"
					>
						{secondaryBadge}
					</span>
				{/if}
				<span class="truncate">Dual subtitles ready below video stage</span>
			</div>
		{/if}

		{#if onToggleVisible}
			<button
				type="button"
				onclick={onToggleVisible}
				aria-label="Hide subtitle strip"
				title="Hide subtitle strip"
				class="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] text-[var(--text-secondary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
			>
				<ChevronDown class="h-3.5 w-3.5" />
			</button>
		{/if}
	</section>
{/if}
