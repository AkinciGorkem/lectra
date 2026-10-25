<script lang="ts">
	import type { Snippet } from 'svelte';
	import { isTauri } from '@tauri-apps/api/core';
	import { getCurrentWindow } from '@tauri-apps/api/window';
	import {
		Copy,
		Download,
		Lock,
		LockOpen,
		Minus,
		PictureInPicture2,
		Search,
		Square,
		Timer,
		X
	} from 'lucide-svelte';

	interface TitlebarProps {
		workspaceLabel?: string;
		shortcutLocked?: boolean;
		pipActive?: boolean;
		downloadsOpen?: boolean;
		activeDownloadsCount?: number;
		onOpenPalette?: () => void;
		onToggleShortcutLock?: () => void;
		onTogglePip?: () => void;
		onToggleDownloads?: () => void;
		pomodoro?: Snippet;
	}

	let {
		workspaceLabel = 'Workspace',
		shortcutLocked = false,
		pipActive = false,
		downloadsOpen = false,
		activeDownloadsCount = 0,
		onOpenPalette,
		onToggleShortcutLock,
		onTogglePip,
		onToggleDownloads,
		pomodoro
	}: TitlebarProps = $props();

	let isMaximized = $state(false);

	$effect(() => {
		if (!isTauri()) {
			return;
		}

		let active = true;
		let unlisten: (() => void) | undefined;
		const appWindow = getCurrentWindow();

		async function syncMaximizedState() {
			try {
				const maximized = await appWindow.isMaximized();
				if (active) {
					isMaximized = maximized;
				}
			} catch {
				// Window query can reject while closing.
			}
		}

		async function attachResizeListener() {
			await syncMaximizedState();
			const stop = await appWindow.onResized(() => {
				void syncMaximizedState();
			});
			if (active) {
				unlisten = stop;
			} else {
				stop();
			}
		}

		void attachResizeListener().catch(() => undefined);

		return () => {
			active = false;
			unlisten?.();
		};
	});

	async function handleMinimize() {
		if (!isTauri()) return;
		await getCurrentWindow().minimize();
	}

	async function handleToggleMaximize() {
		if (!isTauri()) return;
		const appWindow = getCurrentWindow();
		await appWindow.toggleMaximize();
		isMaximized = await appWindow.isMaximized();
	}

	async function handleClose() {
		if (!isTauri()) return;
		await getCurrentWindow().close();
	}
</script>

<header
	data-tauri-drag-region
	class="grid h-9 shrink-0 grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] items-center border-b border-[var(--border-subtle)] bg-transparent pl-3 pr-0 select-none"
>
	<div data-tauri-drag-region class="flex min-w-0 items-center gap-2">
		<span
			class="pointer-events-none flex h-5 w-5 shrink-0 items-center justify-center rounded-[5px] bg-[var(--accent-primary)]/15 text-[11px] font-semibold text-[var(--accent-primary)]"
		>
			L
		</span>
		<span
			class="pointer-events-none shrink-0 text-xs font-semibold tracking-tight text-[var(--text-primary)]"
		>
			Lectra
		</span>
		<span class="pointer-events-none text-xs text-white/20">/</span>
		<span class="pointer-events-none truncate text-xs text-[var(--text-secondary)]">
			{workspaceLabel}
		</span>
	</div>

	<div class="flex items-center justify-center px-2">
		<button
			type="button"
			onclick={() => onOpenPalette?.()}
			aria-label="Open command palette (Ctrl+K)"
			class="flex h-6 w-64 items-center justify-between gap-2 rounded-[5px] border border-[var(--border-subtle)] bg-white/[0.04] px-2.5 text-xs text-[var(--text-secondary)] transition-colors hover:border-white/15 hover:bg-white/[0.08] hover:text-[var(--text-primary)]"
		>
			<span class="flex items-center gap-1.5 truncate">
				<Search class="h-3.5 w-3.5 shrink-0 opacity-80" />
				<span class="truncate">Search commands...</span>
			</span>
			<kbd
				class="shrink-0 rounded border border-white/10 bg-white/[0.06] px-1.5 py-0.5 font-sans text-[10px] leading-none text-[var(--text-secondary)]"
			>
				Ctrl+K
			</kbd>
		</button>
	</div>

	<div data-tauri-drag-region class="flex h-full min-w-0 items-center justify-end">
		<div class="flex items-center gap-1 pr-2">
			<div data-slot="pomodoro" class="flex items-center">
				{#if pomodoro}
					{@render pomodoro()}
				{:else}
					<span
						title="Pomodoro timer"
						class="inline-flex h-6 items-center gap-1.5 rounded-[5px] border border-[var(--border-subtle)] bg-white/[0.03] px-2 text-[11px] text-[var(--text-secondary)]"
					>
						<Timer class="h-3 w-3 opacity-75" />
						<span>Focus</span>
					</span>
				{/if}
			</div>

			<button
				type="button"
				onclick={() => onToggleShortcutLock?.()}
				aria-pressed={shortcutLocked}
				aria-label={shortcutLocked ? 'Unlock global shortcuts' : 'Lock global shortcuts'}
				title={shortcutLocked ? 'Shortcuts locked' : 'Shortcuts unlocked'}
				class="flex h-6 w-7 items-center justify-center rounded-[5px] transition-colors {shortcutLocked
					? 'bg-[var(--accent-primary)]/15 text-[var(--accent-primary)] hover:bg-[var(--accent-primary)]/25'
					: 'text-[var(--text-secondary)] hover:bg-white/[0.08] hover:text-[var(--text-primary)]'}"
			>
				{#if shortcutLocked}
					<Lock class="h-3.5 w-3.5" />
				{:else}
					<LockOpen class="h-3.5 w-3.5" />
				{/if}
			</button>

			<button
				type="button"
				onclick={() => onTogglePip?.()}
				aria-pressed={pipActive}
				aria-label={pipActive ? 'Close Mini PiP' : 'Open Mini PiP'}
				title={pipActive ? 'Mini PiP active' : 'Toggle Mini PiP'}
				class="flex h-6 w-7 items-center justify-center rounded-[5px] transition-colors {pipActive
					? 'bg-[var(--accent-primary)]/15 text-[var(--accent-primary)] hover:bg-[var(--accent-primary)]/25'
					: 'text-[var(--text-secondary)] hover:bg-white/[0.08] hover:text-[var(--text-primary)]'}"
			>
				<PictureInPicture2 class="h-3.5 w-3.5" />
			</button>

			<button
				type="button"
				onclick={() => onToggleDownloads?.()}
				aria-pressed={downloadsOpen}
				aria-label={downloadsOpen ? 'Close Downloads drawer' : 'Open Downloads drawer'}
				title={activeDownloadsCount > 0
					? `Downloads (${activeDownloadsCount} active/pending)`
					: 'Offline Downloads & Vault'}
				class="relative flex h-6 items-center justify-center gap-1 rounded-[5px] px-1.5 transition-colors {downloadsOpen
					? 'bg-[var(--accent-primary)]/15 text-[var(--accent-primary)] hover:bg-[var(--accent-primary)]/25'
					: 'text-[var(--text-secondary)] hover:bg-white/[0.08] hover:text-[var(--text-primary)]'}"
			>
				<Download class="h-3.5 w-3.5" />
				{#if activeDownloadsCount > 0}
					<span
						class="rounded-full bg-[var(--accent-primary)] px-1 text-[10px] leading-tight font-semibold tabular-nums text-[#101418]"
					>
						{activeDownloadsCount}
					</span>
				{/if}
			</button>
		</div>

		<div class="h-4 w-px bg-[var(--border-subtle)]"></div>

		<div class="flex h-full items-stretch">
			<button
				type="button"
				onclick={() => void handleMinimize()}
				aria-label="Minimize window"
				title="Minimize"
				class="flex h-9 w-[46px] items-center justify-center text-[var(--text-secondary)] transition-colors hover:bg-white/[0.08] hover:text-[var(--text-primary)] active:bg-white/[0.05]"
			>
				<Minus class="h-3.5 w-3.5" />
			</button>

			<button
				type="button"
				onclick={() => void handleToggleMaximize()}
				aria-label={isMaximized ? 'Restore window' : 'Maximize window'}
				title={isMaximized ? 'Restore' : 'Maximize'}
				class="flex h-9 w-[46px] items-center justify-center text-[var(--text-secondary)] transition-colors hover:bg-white/[0.08] hover:text-[var(--text-primary)] active:bg-white/[0.05]"
			>
				{#if isMaximized}
					<Copy class="h-3 w-3" />
				{:else}
					<Square class="h-3 w-3" />
				{/if}
			</button>

			<button
				type="button"
				onclick={() => void handleClose()}
				aria-label="Close window"
				title="Close"
				class="flex h-9 w-[46px] items-center justify-center text-[var(--text-secondary)] transition-colors hover:bg-[#C42B1C] hover:text-white active:bg-[#B22719]"
			>
				<X class="h-3.5 w-3.5" />
			</button>
		</div>
	</div>
</header>
