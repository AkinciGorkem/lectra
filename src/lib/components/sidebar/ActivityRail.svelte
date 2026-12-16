<script lang="ts">
	import {
		BarChart3,
		Download,
		LayoutGrid,
		MonitorPlay,
		PanelLeftClose,
		PanelLeftOpen,
		Settings
	} from 'lucide-svelte';
	import { downloadsStore } from '../../state/downloads.svelte';
	import { libraryStore, type AppView } from '../../state/library.svelte';

	interface ActivityRailProps {
		settingsOpen?: boolean;
		onOpenSettings?: () => void;
	}

	interface NavItem {
		view: AppView;
		label: string;
		icon: typeof MonitorPlay;
	}

	let { settingsOpen = false, onOpenSettings }: ActivityRailProps = $props();

	const NAV_ITEMS: readonly NavItem[] = [
		{ view: 'workspace', label: 'Workspace (Player)', icon: MonitorPlay },
		{ view: 'library', label: 'Course Library', icon: LayoutGrid },
		{ view: 'analytics', label: 'Study Analytics', icon: BarChart3 }
	];

	function handleSelectView(view: AppView): void {
		libraryStore.setView(view);
		if (view === 'library' && libraryStore.courses.length === 0) {
			void libraryStore.loadCourses();
		}
	}
</script>

<nav
	aria-label="Primary navigation"
	class="flex w-12 shrink-0 flex-col items-center justify-between border-r border-[var(--border-subtle)] bg-[var(--surface-elevated)]/70 py-2 select-none"
>
	<div class="flex flex-col items-center gap-1">
		{#each NAV_ITEMS as item (item.view)}
			{@const isActive = libraryStore.activeView === item.view}
			{@const Icon = item.icon}
			<button
				type="button"
				onclick={() => handleSelectView(item.view)}
				aria-label={item.label}
				aria-current={isActive ? 'page' : undefined}
				title={item.label}
				class="group relative flex h-9 w-9 items-center justify-center rounded-[7px] transition-colors {isActive
					? 'bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
					: 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
			>
				{#if isActive}
					<span
						aria-hidden="true"
						class="absolute left-0 top-2 bottom-2 w-[3px] rounded-r-full bg-[var(--accent-primary)]"
					></span>
				{/if}
				<Icon class="h-4 w-4" />
				{#if item.view === 'library' && libraryStore.totalMissingFiles > 0}
					<span
						aria-label="{libraryStore.totalMissingFiles} missing offline files"
						class="absolute top-1.5 right-1.5 h-1.5 w-1.5 rounded-full bg-[var(--status-danger)]"
					></span>
				{/if}
			</button>
		{/each}
	</div>

	<div class="flex flex-col items-center gap-1">
		<div class="my-1 h-px w-6 bg-[var(--border-subtle)]"></div>

		<button
			type="button"
			onclick={() => {
				if (libraryStore.activeView !== 'workspace') {
					libraryStore.setView('workspace');
					libraryStore.setSidebarOpen(true);
				} else {
					libraryStore.toggleSidebar();
				}
			}}
			aria-pressed={libraryStore.activeView === 'workspace' && libraryStore.sidebarOpen}
			aria-label={libraryStore.sidebarOpen
				? 'Collapse curriculum sidebar (Ctrl+B)'
				: 'Expand curriculum sidebar (Ctrl+B)'}
			title={libraryStore.sidebarOpen
				? 'Hide Curriculum (Ctrl+B)'
				: 'Show Curriculum (Ctrl+B)'}
			class="flex h-9 w-9 items-center justify-center rounded-[7px] transition-colors {libraryStore.activeView ===
				'workspace' && libraryStore.sidebarOpen
				? 'bg-white/[0.08] text-[var(--text-primary)]'
				: 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
		>
			{#if libraryStore.sidebarOpen}
				<PanelLeftClose class="h-4 w-4" />
			{:else}
				<PanelLeftOpen class="h-4 w-4" />
			{/if}
		</button>

		<button
			type="button"
			onclick={() => downloadsStore.toggleDrawer()}
			aria-pressed={downloadsStore.drawerOpen}
			aria-label={downloadsStore.drawerOpen
				? 'Close Downloads drawer'
				: 'Open Downloads drawer'}
			title={downloadsStore.activeAndPendingCount > 0
				? `Downloads (${downloadsStore.activeAndPendingCount} active)`
				: 'Downloads & Offline Vault'}
			class="relative flex h-9 w-9 items-center justify-center rounded-[7px] transition-colors {downloadsStore.drawerOpen
				? 'bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
				: 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
		>
			<Download class="h-4 w-4" />
			{#if downloadsStore.activeAndPendingCount > 0}
				<span
					class="absolute -top-0.5 -right-0.5 flex h-4 min-w-4 items-center justify-center rounded-full bg-[var(--accent-primary)] px-1 text-[9px] leading-none font-bold tabular-nums text-[#101418]"
				>
					{downloadsStore.activeAndPendingCount > 99
						? '99+'
						: downloadsStore.activeAndPendingCount}
				</span>
			{/if}
		</button>

		<button
			type="button"
			onclick={() => onOpenSettings?.()}
			aria-pressed={settingsOpen}
			aria-label="Ecosystem & App Settings"
			title="Ecosystem & App Settings"
			class="flex h-9 w-9 items-center justify-center rounded-[7px] transition-colors {settingsOpen
				? 'bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
				: 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
		>
			<Settings class="h-4 w-4" />
		</button>
	</div>
</nav>
