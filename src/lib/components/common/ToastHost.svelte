<script lang="ts">
	import {
		AlertCircle,
		CheckCircle2,
		Info,
		TriangleAlert,
		X
	} from 'lucide-svelte';
	import { toastStore, type ToastKind } from '../../state/toasts.svelte';

	interface ToastStyle {
		icon: typeof Info;
		borderClass: string;
		iconClass: string;
	}

	const TOAST_STYLES: Record<ToastKind, ToastStyle> = {
		info: {
			icon: Info,
			borderClass: 'border-[var(--accent-primary)]/40',
			iconClass: 'text-[var(--accent-primary)]'
		},
		success: {
			icon: CheckCircle2,
			borderClass: 'border-[#6CCB5F]/45',
			iconClass: 'text-[var(--status-success)]'
		},
		warning: {
			icon: TriangleAlert,
			borderClass: 'border-[var(--status-warning-border)]',
			iconClass: 'text-[var(--status-warning)]'
		},
		error: {
			icon: AlertCircle,
			borderClass: 'border-[var(--status-danger-border)]',
			iconClass: 'text-[var(--status-danger)]'
		}
	};
</script>

{#if toastStore.items.length > 0}
	<div
		aria-live="polite"
		aria-label="Notifications"
		class="pointer-events-none fixed right-3 bottom-3 z-40 flex w-[296px] max-w-[calc(100vw-24px)] flex-col gap-2"
	>
		{#each toastStore.items as toast (toast.id)}
			{@const style = TOAST_STYLES[toast.kind]}
			{@const Icon = style.icon}
			<div
				role={toast.kind === 'error' || toast.kind === 'warning' ? 'alert' : 'status'}
				class="pointer-events-auto fluent-flyout flex items-start gap-2.5 border p-3 text-xs text-[var(--text-primary)] {style.borderClass}"
			>
				<Icon class="mt-0.5 h-4 w-4 shrink-0 {style.iconClass}" />

				<div class="min-w-0 flex-1 space-y-1">
					<p class="font-semibold leading-snug text-[var(--text-primary)]">
						{toast.title}
					</p>

					{#if toast.message}
						<p class="break-words text-[11px] leading-relaxed text-[var(--text-secondary)]">
							{toast.message}
						</p>
					{/if}

					{#if toast.action}
						<div class="pt-1">
							<button
								type="button"
								onclick={() => toastStore.runAction(toast.id)}
								class="fluent-btn-accent inline-flex h-6 items-center rounded-[5px] px-2.5 text-[11px] font-semibold transition-colors"
							>
								{toast.action.label}
							</button>
						</div>
					{/if}
				</div>

				<button
					type="button"
					onclick={() => toastStore.dismiss(toast.id)}
					aria-label="Dismiss notification"
					class="shrink-0 rounded-[5px] p-1 text-[var(--text-muted)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
				>
					<X class="h-3.5 w-3.5" />
				</button>
			</div>
		{/each}
	</div>
{/if}
