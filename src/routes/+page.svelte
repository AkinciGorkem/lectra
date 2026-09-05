<script lang="ts">
	import { isTauri } from '@tauri-apps/api/core';
	import { emit } from '@tauri-apps/api/event';
	import { BookOpen, MonitorPlay, NotebookPen } from 'lucide-svelte';
	import AccountSwitcher from '../lib/components/library/AccountSwitcher.svelte';
	import StageAnchor from '../lib/components/player/StageAnchor.svelte';
	import Titlebar from '../lib/components/titlebar/Titlebar.svelte';
	import { WEBVIEW_READY_EVENT, getWindowBackdropStatus } from '../lib/ipc';
	import { accountsStore } from '../lib/state/accounts.svelte';
	import { overlayStore } from '../lib/state/overlay.svelte';
	import type { BackdropStatus } from '../lib/types';

	const FALLBACK_BACKDROP: BackdropStatus = {
		mica_applied: false,
		fallback_hex: '#292929'
	};

	let backdrop = $state<BackdropStatus>(FALLBACK_BACKDROP);
	let shortcutLocked = $state(false);
	let pipActive = $state(false);

	const backdropClass = $derived(backdrop.mica_applied ? 'mica-active' : 'mica-fallback');
	const workspaceLabel = $derived(accountsStore.activeAccount?.label ?? 'Workspace');

	$effect(() => {
		if (!isTauri()) {
			return;
		}

		let active = true;

		async function initializeWorkspace() {
			try {
				const status = await getWindowBackdropStatus();
				if (active) {
					backdrop = status;
				}
			} catch {
				if (active) {
					backdrop = FALLBACK_BACKDROP;
				}
			}

			if (active) {
				await accountsStore.loadAccounts();
			}
		}

		void initializeWorkspace();
		void emit(WEBVIEW_READY_EVENT);

		return () => {
			active = false;
		};
	});
</script>

<div
	data-overlay-open={overlayStore.hasActiveOverlay ? 'true' : 'false'}
	class="flex h-screen w-screen flex-col overflow-hidden text-[var(--text-primary)] {backdropClass}"
>
	<Titlebar
		{workspaceLabel}
		{shortcutLocked}
		{pipActive}
		onToggleShortcutLock={() => {
			shortcutLocked = !shortcutLocked;
		}}
		onTogglePip={() => {
			pipActive = !pipActive;
		}}
	/>

	<AccountSwitcher
		onOverlayChange={(open) => {
			if (open) {
				overlayStore.openOverlay('account-modal');
			} else {
				overlayStore.closeOverlay('account-modal');
			}
		}}
	/>

	<main class="grid min-h-0 flex-1 grid-cols-[260px_minmax(0,1fr)_320px] divide-x divide-[var(--border-subtle)]">
		<aside class="flex min-h-0 flex-col bg-transparent">
			<div class="flex items-center gap-2 border-b border-[var(--border-subtle)] px-4 py-3 text-xs font-medium tracking-wide text-[var(--text-secondary)] uppercase">
				<BookOpen class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
				<span>Curriculum</span>
			</div>
			<div class="flex flex-1 flex-col items-center justify-center gap-2 px-5 text-center">
				<p class="text-sm font-medium text-[var(--text-primary)]">No course loaded</p>
				<p class="text-xs leading-relaxed text-[var(--text-secondary)]">
					{#if accountsStore.activeAccount}
						Sync {accountsStore.activeAccount.label} ({accountsStore.activeAccount.portal_subdomain}.udemy.com)
						to pull courses and curriculum into your local library.
					{:else}
						Connect a Udemy account above to sync your library and browse lessons here.
					{/if}
				</p>
			</div>
		</aside>

		<section class="fluent-surface-base flex min-h-0 flex-col">
			<div class="flex items-center gap-2 border-b border-[var(--border-subtle)] px-4 py-3 text-xs font-medium tracking-wide text-[var(--text-secondary)] uppercase">
				<MonitorPlay class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
				<span>Stage</span>
			</div>
			<StageAnchor class="relative flex min-h-0 flex-1 flex-col items-center justify-center gap-3 p-8 text-center">
				<div class="fluent-card flex h-12 w-12 items-center justify-center rounded-xl">
					<MonitorPlay class="h-5 w-5 text-[var(--accent-primary)]" />
				</div>
				<div class="max-w-sm space-y-1">
					<h1 class="text-base font-semibold text-[var(--text-primary)]">Ready for your next lesson</h1>
					<p class="text-xs leading-relaxed text-[var(--text-secondary)]">
						Select a lesson once a course is synced to start watching and coding along.
					</p>
				</div>
			</StageAnchor>
		</section>

		<aside class="flex min-h-0 flex-col bg-transparent">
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
