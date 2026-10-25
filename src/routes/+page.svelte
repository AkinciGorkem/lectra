<script lang="ts">
	import { isTauri } from '@tauri-apps/api/core';
	import { emit, emitTo, listen, type UnlistenFn } from '@tauri-apps/api/event';
	import { untrack } from 'svelte';
	import { BookOpen, NotebookPen } from 'lucide-svelte';
	import DownloadsDrawer from '../lib/components/downloads/DownloadsDrawer.svelte';
	import AccountSwitcher from '../lib/components/library/AccountSwitcher.svelte';
	import PlayerStage from '../lib/components/player/PlayerStage.svelte';
	import Titlebar from '../lib/components/titlebar/Titlebar.svelte';
	import {
		PIP_READY_EVENT,
		PIP_STATE_EVENT,
		PIP_SYNC_EVENT,
		SHORTCUT_LOCK_CHANGED_EVENT,
		TRAY_TOGGLE_DOWNLOADS_EVENT,
		TRAY_TOGGLE_PIP_EVENT,
		WEBVIEW_READY_EVENT,
		getWindowBackdropStatus,
		setShortcutLock,
		togglePipMode
	} from '../lib/ipc';
	import { accountsStore } from '../lib/state/accounts.svelte';
	import { downloadsStore } from '../lib/state/downloads.svelte';
	import { overlayStore } from '../lib/state/overlay.svelte';
	import { playerStore } from '../lib/state/player.svelte';
	import type { BackdropStatus, PipPlaybackSnapshot } from '../lib/types';

	const FALLBACK_BACKDROP: BackdropStatus = {
		mica_applied: false,
		fallback_hex: '#292929'
	};

	let backdrop = $state<BackdropStatus>(FALLBACK_BACKDROP);
	let shortcutLocked = $state(false);
	let pipActive = $state(false);

	const backdropClass = $derived(backdrop.mica_applied ? 'mica-active' : 'mica-fallback');
	const workspaceLabel = $derived(accountsStore.activeAccount?.label ?? 'Workspace');

	function pushPipSnapshot(): void {
		if (!isTauri() || !pipActive) {
			return;
		}
		const snapshot: PipPlaybackSnapshot = {
			mounted: playerStore.mounted,
			isPlaying: playerStore.isPlaying,
			currentTimeSec: untrack(() => playerStore.currentTimeSec),
			durationSec: playerStore.durationSec,
			playbackRate: playerStore.playbackRate
		};
		void emitTo('pip', PIP_SYNC_EVENT, snapshot).catch(() => undefined);
	}

	$effect(() => {
		if (!isTauri()) {
			return;
		}

		let active = true;
		const unlisteners: UnlistenFn[] = [];

		function registerListener<T>(eventName: string, handler: (payload: T) => void): void {
			void listen<T>(eventName, (event) => {
				if (active) {
					handler(event.payload);
				}
			})
				.then((fn) => {
					if (active) {
						unlisteners.push(fn);
					} else {
						fn();
					}
				})
				.catch(() => undefined);
		}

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
				await Promise.all([accountsStore.loadAccounts(), downloadsStore.init()]);
			}
		}

		registerListener<boolean>(SHORTCUT_LOCK_CHANGED_EVENT, (locked) => {
			shortcutLocked = locked;
		});
		registerListener<boolean>(PIP_STATE_EVENT, (enabled) => {
			pipActive = enabled;
			if (enabled) {
				pushPipSnapshot();
			}
		});
		registerListener<unknown>(TRAY_TOGGLE_PIP_EVENT, () => {
			void handleTogglePip(!pipActive);
		});
		registerListener<unknown>(TRAY_TOGGLE_DOWNLOADS_EVENT, () => {
			void downloadsStore.togglePauseAll();
		});
		registerListener<unknown>(PIP_READY_EVENT, () => {
			pushPipSnapshot();
		});

		void initializeWorkspace();
		void emit(WEBVIEW_READY_EVENT);

		return () => {
			active = false;
			for (const unlisten of unlisteners) {
				unlisten();
			}
		};
	});

	$effect(() => {
		pushPipSnapshot();
	});

	async function handleToggleShortcutLock(): Promise<void> {
		const nextLocked = !shortcutLocked;
		shortcutLocked = nextLocked;
		if (!isTauri()) {
			return;
		}
		try {
			shortcutLocked = await setShortcutLock(nextLocked);
		} catch {
			shortcutLocked = !nextLocked;
		}
	}

	async function handleTogglePip(nextEnabled = !pipActive): Promise<void> {
		if (!isTauri()) {
			pipActive = nextEnabled;
			return;
		}
		try {
			pipActive = await togglePipMode(nextEnabled);
		} catch {
			// Backend state event or next user toggle will reconcile.
		}
	}
</script>

<div
	data-overlay-open={overlayStore.hasActiveOverlay ? 'true' : 'false'}
	class="flex h-screen w-screen flex-col overflow-hidden text-[var(--text-primary)] {backdropClass}"
>
	<Titlebar
		{workspaceLabel}
		{shortcutLocked}
		{pipActive}
		downloadsOpen={downloadsStore.drawerOpen}
		activeDownloadsCount={downloadsStore.activeAndPendingCount}
		onToggleShortcutLock={() => {
			void handleToggleShortcutLock();
		}}
		onTogglePip={() => {
			void handleTogglePip();
		}}
		onToggleDownloads={() => {
			downloadsStore.toggleDrawer();
		}}
	/>

	<DownloadsDrawer />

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
			<PlayerStage />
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
