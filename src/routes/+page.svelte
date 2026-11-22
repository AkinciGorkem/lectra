<script lang="ts">
	import { isTauri } from '@tauri-apps/api/core';
	import { emit, emitTo, listen, type UnlistenFn } from '@tauri-apps/api/event';
	import { untrack } from 'svelte';
	import { BarChart3, LayoutGrid, MonitorPlay } from 'lucide-svelte';
	import CommandPalette from '../lib/components/command-palette/CommandPalette.svelte';
	import DownloadsDrawer from '../lib/components/downloads/DownloadsDrawer.svelte';
	import AccountSwitcher from '../lib/components/library/AccountSwitcher.svelte';
	import LibraryView from '../lib/components/library/LibraryView.svelte';
	import PlayerStage from '../lib/components/player/PlayerStage.svelte';
	import ActivityRail from '../lib/components/sidebar/ActivityRail.svelte';
	import CurriculumSidebar from '../lib/components/sidebar/CurriculumSidebar.svelte';
	import Titlebar from '../lib/components/titlebar/Titlebar.svelte';
	import WorkspacePane from '../lib/components/workspace/WorkspacePane.svelte';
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
	import { libraryStore } from '../lib/state/library.svelte';
	import { overlayStore } from '../lib/state/overlay.svelte';
	import { playerStore } from '../lib/state/player.svelte';
	import type {
		ActiveSubtitlesSnapshot,
		BackdropStatus,
		PipPlaybackSnapshot
	} from '../lib/types';

	const FALLBACK_BACKDROP: BackdropStatus = {
		mica_applied: false,
		fallback_hex: '#292929'
	};

	let backdrop = $state<BackdropStatus>(FALLBACK_BACKDROP);
	let shortcutLocked = $state(false);
	let pipActive = $state(false);
	let paletteOpen = $state(false);
	let activeSubtitles = $state<ActiveSubtitlesSnapshot>({
		primaryText: null,
		secondaryText: null,
		primaryLang: 'EN',
		secondaryLang: undefined
	});
	let prevSyncing = false;
	let accountsReady = $state(false);

	const backdropClass = $derived(backdrop.mica_applied ? 'mica-active' : 'mica-fallback');
	const workspaceLabel = $derived(
		libraryStore.selectedCourse?.title ?? accountsStore.activeAccount?.label ?? 'Workspace'
	);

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
				if (active) {
					accountsReady = true;
				}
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
		const accountId = accountsStore.activeAccountId;
		if (!isTauri() || !accountsReady) {
			return;
		}
		void libraryStore.loadCourses(accountId);
	});

	$effect(() => {
		const isSyncing = accountsStore.syncing;
		if (prevSyncing && !isSyncing && isTauri()) {
			void libraryStore.loadCourses(accountsStore.activeAccountId);
			if (libraryStore.selectedCourseId !== null && libraryStore.selectedAccountId !== null) {
				void libraryStore.selectCourse(
					libraryStore.selectedCourseId,
					libraryStore.selectedAccountId,
					false
				);
			}
		}
		prevSyncing = isSyncing;
	});

	$effect(() => {
		pushPipSnapshot();
	});

	$effect(() => {
		const onKeyDown = (event: KeyboardEvent): void => {
			if (
				(event.ctrlKey || event.metaKey) &&
				!event.altKey &&
				!event.shiftKey &&
				event.key.toLowerCase() === 'k'
			) {
				event.preventDefault();
				paletteOpen = !paletteOpen;
				return;
			}

			if (
				(event.ctrlKey || event.metaKey) &&
				!event.altKey &&
				!event.shiftKey &&
				event.key.toLowerCase() === 'b'
			) {
				event.preventDefault();
				libraryStore.toggleSidebar();
			}
		};

		window.addEventListener('keydown', onKeyDown);
		return () => {
			window.removeEventListener('keydown', onKeyDown);
		};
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
		onOpenPalette={() => {
			paletteOpen = true;
		}}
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

	<CommandPalette
		open={paletteOpen}
		onClose={() => {
			paletteOpen = false;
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

	<main class="flex min-h-0 flex-1 overflow-hidden">
		<ActivityRail />

		{#if libraryStore.activeView === 'workspace'}
			<div class="flex min-h-0 min-w-0 flex-1 overflow-hidden">
				{#if libraryStore.sidebarOpen}
					<CurriculumSidebar />
				{/if}

				<section class="fluent-surface-base flex min-h-0 min-w-0 flex-1 flex-col">
					<PlayerStage
						primarySubtitle={activeSubtitles.primaryText}
						secondarySubtitle={activeSubtitles.secondaryText}
						primaryLang={activeSubtitles.primaryLang}
						secondaryLang={activeSubtitles.secondaryLang}
					/>
				</section>

				<div class="flex min-h-0 w-[320px] shrink-0 flex-col border-l border-[var(--border-subtle)]">
					<WorkspacePane
						onActiveSubtitlesChange={(snapshot) => {
							activeSubtitles = snapshot;
						}}
					/>
				</div>
			</div>
		{:else if libraryStore.activeView === 'library'}
			<LibraryView />
		{:else}
			<section
				aria-label="Study analytics"
				class="fluent-surface-base flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center gap-4 p-8 text-center"
			>
				<div class="fluent-card flex h-12 w-12 items-center justify-center rounded-xl">
					<BarChart3 class="h-5 w-5 text-[var(--accent-primary)]" />
				</div>
				<div class="max-w-md space-y-1">
					<h1 class="text-base font-semibold text-[var(--text-primary)]">Study Analytics</h1>
					<p class="text-xs leading-relaxed text-[var(--text-secondary)]">
						Tracking {libraryStore.courses.length} synced courses across your local SQLite
						library. Detailed streak heatmaps and study velocity charts live here.
					</p>
				</div>
				<div class="flex items-center gap-2">
					<button
						type="button"
						onclick={() => libraryStore.setView('library')}
						class="fluent-btn-accent inline-flex h-8 items-center gap-1.5 rounded-[6px] px-3 text-xs font-semibold transition-colors"
					>
						<LayoutGrid class="h-3.5 w-3.5" />
						<span>Open Library</span>
					</button>
					<button
						type="button"
						onclick={() => libraryStore.setView('workspace')}
						class="inline-flex h-8 items-center gap-1.5 rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-elevated)] px-3 text-xs font-medium text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-hover)]"
					>
						<MonitorPlay class="h-3.5 w-3.5" />
						<span>Back to Player</span>
					</button>
				</div>
			</section>
		{/if}
	</main>
</div>
