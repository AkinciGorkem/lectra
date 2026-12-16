<script lang="ts">
	import { isTauri } from '@tauri-apps/api/core';
	import { load } from '@tauri-apps/plugin-store';
	import { onDestroy } from 'svelte';
	import {
		Check,
		Copy,
		Cpu,
		KeyRound,
		LoaderCircle,
		Play,
		Plug,
		Radio,
		RefreshCw,
		Settings,
		SlidersHorizontal,
		TriangleAlert,
		X
	} from 'lucide-svelte';
	import {
		generateLocalPairingToken,
		listWasmPlugins,
		runWasmPluginExport,
		setDiscordPresenceEnabled
	} from '../../ipc';
	import { libraryStore } from '../../state/library.svelte';
	import { overlayStore } from '../../state/overlay.svelte';
	import { toastStore } from '../../state/toasts.svelte';
	import {
		formatAppError,
		type DiscordPresenceStatusDto,
		type PairingTokenDto,
		type WasmExportResultDto,
		type WasmPluginInfoDto
	} from '../../types';

	interface EcosystemSettingsModalProps {
		open: boolean;
		onClose: () => void;
	}

	const OVERLAY_ID = 'ecosystem-settings';
	const DEFAULT_LOCAL_ENDPOINT = 'http://127.0.0.1:47720';
	const DEFAULT_PAIRING_HEADER = 'X-Lectra-Pairing-Token';
	const SETTINGS_STORE_FILE = 'settings.json';
	const START_MINIMIZED_TO_TRAY_KEY = 'start_minimized_to_tray';

	let { open, onClose }: EcosystemSettingsModalProps = $props();

	let pairing = $state<PairingTokenDto | null>(null);
	let pairingBusy = $state(false);
	let copiedKey = $state<string | null>(null);

	let plugins = $state<WasmPluginInfoDto[]>([]);
	let pluginsLoading = $state(false);
	let pluginsError = $state<string | null>(null);
	let selectedPluginId = $state('');
	let selectedCourseId = $state<number | null>(null);
	let exportRunning = $state(false);
	let exportResult = $state<WasmExportResultDto | null>(null);

	let discordStatus = $state<DiscordPresenceStatusDto>({ enabled: false, connected: false });
	let discordBusy = $state(false);

	let startMinimizedToTray = $state(false);
	let startupLoading = $state(false);
	let startupSaving = $state(false);

	let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

	const courses = $derived(libraryStore.courses);
	const effectiveEndpoint = $derived(pairing?.endpoint ?? DEFAULT_LOCAL_ENDPOINT);
	const effectiveHeader = $derived(pairing?.header_name ?? DEFAULT_PAIRING_HEADER);

	const mcpSnippet = $derived.by(() => {
		const tokenValue = pairing?.token ?? '<rotate-token-above>';
		return JSON.stringify(
			{
				mcpServers: {
					lectra: {
						url: `${effectiveEndpoint}/mcp`,
						headers: {
							[effectiveHeader]: tokenValue
						}
					}
				}
			},
			null,
			2
		);
	});

	const canRunWasmExport = $derived(
		!exportRunning && selectedPluginId.length > 0 && selectedCourseId !== null
	);

	function clearCopyTimer(): void {
		if (copyResetTimer !== null) {
			clearTimeout(copyResetTimer);
			copyResetTimer = null;
		}
	}

	async function copyText(key: string, value: string, label: string): Promise<void> {
		try {
			await navigator.clipboard.writeText(value);
			clearCopyTimer();
			copiedKey = key;
			copyResetTimer = setTimeout(() => {
				copiedKey = null;
				copyResetTimer = null;
			}, 1800);
			toastStore.success(`${label} copied`);
		} catch (err: unknown) {
			toastStore.error(`Failed to copy ${label.toLowerCase()}`, formatAppError(err));
		}
	}

	async function loadPlugins(): Promise<void> {
		if (!isTauri()) {
			return;
		}
		pluginsLoading = true;
		pluginsError = null;
		try {
			const loaded = await listWasmPlugins();
			plugins = loaded;
			const firstPlugin = loaded[0];
			if (!firstPlugin) {
				selectedPluginId = '';
			} else if (!loaded.some((plugin) => plugin.id === selectedPluginId)) {
				selectedPluginId = firstPlugin.id;
			}
		} catch (err: unknown) {
			const message = formatAppError(err);
			pluginsError = message;
			toastStore.error('Failed to load WASM plugins', message);
		} finally {
			pluginsLoading = false;
		}
	}

	async function loadStartupPreference(): Promise<void> {
		if (!isTauri()) {
			return;
		}
		startupLoading = true;
		try {
			const store = await load(SETTINGS_STORE_FILE);
			const stored = await store.get<boolean>(START_MINIMIZED_TO_TRAY_KEY);
			startMinimizedToTray = stored === true;
		} catch (err: unknown) {
			toastStore.error('Failed to read startup preference', formatAppError(err));
		} finally {
			startupLoading = false;
		}
	}

	async function handleRotatePairingToken(): Promise<void> {
		if (pairingBusy) {
			return;
		}
		if (!isTauri()) {
			toastStore.warning('Desktop runtime required', 'Pairing tokens are issued by the Lectra host.');
			return;
		}
		pairingBusy = true;
		try {
			pairing = await generateLocalPairingToken();
			toastStore.success(
				'Pairing token rotated',
				'Previous tokens are immediately invalidated on 127.0.0.1:47720.'
			);
		} catch (err: unknown) {
			toastStore.error('Failed to rotate pairing token', formatAppError(err));
		} finally {
			pairingBusy = false;
		}
	}

	async function handleRunWasmExport(): Promise<void> {
		if (!canRunWasmExport || selectedCourseId === null) {
			return;
		}
		if (!isTauri()) {
			toastStore.warning('Desktop runtime required', 'Extism WASM plugins run inside the desktop host.');
			return;
		}
		exportRunning = true;
		try {
			const result = await runWasmPluginExport(selectedPluginId, selectedCourseId);
			exportResult = result;
			toastStore.success(
				'WASM export complete',
				result.saved_path ? `Saved to ${result.saved_path}` : 'Markdown output ready.'
			);
		} catch (err: unknown) {
			toastStore.error('WASM plugin export failed', formatAppError(err));
		} finally {
			exportRunning = false;
		}
	}

	async function handleToggleDiscord(): Promise<void> {
		if (discordBusy) {
			return;
		}
		const nextEnabled = !discordStatus.enabled;
		if (!isTauri()) {
			discordStatus = { enabled: nextEnabled, connected: false };
			return;
		}
		discordBusy = true;
		try {
			const updated = await setDiscordPresenceEnabled(nextEnabled);
			discordStatus = updated;
			if (!updated.enabled) {
				toastStore.info('Discord Rich Presence disabled');
			} else if (updated.connected) {
				toastStore.success('Discord Rich Presence connected');
			} else {
				toastStore.info(
					'Discord Rich Presence enabled',
					'Will connect automatically when Discord desktop is running.'
				);
			}
		} catch (err: unknown) {
			toastStore.error('Discord Rich Presence error', formatAppError(err));
		} finally {
			discordBusy = false;
		}
	}

	async function handleToggleStartMinimized(): Promise<void> {
		if (startupSaving) {
			return;
		}
		const previous = startMinimizedToTray;
		const next = !previous;
		startMinimizedToTray = next;

		if (!isTauri()) {
			return;
		}

		startupSaving = true;
		try {
			const store = await load(SETTINGS_STORE_FILE);
			await store.set(START_MINIMIZED_TO_TRAY_KEY, next);
			await store.save();
			toastStore.success(
				next ? 'Start minimized to tray enabled' : 'Start minimized to tray disabled',
				'Saved to settings.json for the next launch.'
			);
		} catch (err: unknown) {
			startMinimizedToTray = previous;
			toastStore.error('Failed to save startup preference', formatAppError(err));
		} finally {
			startupSaving = false;
		}
	}

	function handleWindowKeydown(event: KeyboardEvent): void {
		if (event.key === 'Escape' && open) {
			event.preventDefault();
			event.stopPropagation();
			onClose();
		}
	}

	$effect(() => {
		if (open) {
			overlayStore.openOverlay(OVERLAY_ID);
			void loadPlugins();
			void loadStartupPreference();
			if (libraryStore.courses.length === 0 && isTauri()) {
				void libraryStore.loadCourses();
			}
		} else {
			overlayStore.closeOverlay(OVERLAY_ID);
		}
	});

	$effect(() => {
		const firstCourse = courses[0];
		if (!firstCourse) {
			selectedCourseId = null;
			return;
		}
		const currentStillValid =
			selectedCourseId !== null && courses.some((course) => course.id === selectedCourseId);
		if (!currentStillValid) {
			selectedCourseId =
				libraryStore.selectedCourseId !== null &&
				courses.some((course) => course.id === libraryStore.selectedCourseId)
					? libraryStore.selectedCourseId
					: firstCourse.id;
		}
	});

	onDestroy(() => {
		clearCopyTimer();
		overlayStore.closeOverlay(OVERLAY_ID);
	});
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#if open}
	<div
		class="ecosystem-modal fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-[2px]"
		role="presentation"
		onclick={(event) => {
			if (event.target === event.currentTarget) {
				onClose();
			}
		}}
	>
		<div
			role="dialog"
			aria-modal="true"
			aria-labelledby="ecosystem-settings-title"
			class="fluent-flyout flex max-h-[86vh] w-full max-w-[680px] flex-col overflow-hidden text-[var(--text-primary)]"
		>
			<header class="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--border-subtle)] bg-[#292929] px-5 py-3.5">
				<div class="flex min-w-0 items-center gap-2.5">
					<span class="flex h-7 w-7 shrink-0 items-center justify-center rounded-[6px] bg-[var(--accent-subtle)] text-[var(--accent-primary)]">
						<Settings class="h-4 w-4" />
					</span>
					<div class="min-w-0">
						<h2 id="ecosystem-settings-title" class="truncate text-sm font-semibold text-[var(--text-primary)]">
							Ecosystem &amp; App Settings
						</h2>
						<p class="truncate text-[11px] text-[var(--text-secondary)]">
							Local MCP bridge, sandboxed Extism WASM exporters, Discord presence, and tray behavior
						</p>
					</div>
				</div>

				<button
					type="button"
					onclick={onClose}
					aria-label="Close settings modal"
					class="rounded-[6px] p-1.5 text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
				>
					<X class="h-4 w-4" />
				</button>
			</header>

			<div class="min-h-0 flex-1 space-y-4 overflow-y-auto bg-[#202020] p-5">
				<section
					aria-labelledby="pairing-section-title"
					class="rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C] p-4"
				>
					<div class="flex flex-wrap items-start justify-between gap-3">
						<div class="space-y-0.5">
							<h3 id="pairing-section-title" class="flex items-center gap-2 text-xs font-semibold text-[var(--text-primary)]">
								<Plug class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
								<span>Browser Companion &amp; MCP Pairing</span>
							</h3>
							<p class="text-[11px] leading-relaxed text-[var(--text-secondary)]">
								Authenticate the Manifest V3 browser extension and local MCP clients (Claude Code /
								Cursor) against <span class="font-mono text-[var(--text-primary)]">{effectiveEndpoint}</span>.
							</p>
						</div>

						<button
							type="button"
							disabled={pairingBusy}
							onclick={() => void handleRotatePairingToken()}
							class="fluent-btn-accent inline-flex h-7 shrink-0 items-center gap-1.5 rounded-[6px] px-2.5 text-xs font-semibold transition-colors disabled:opacity-50"
						>
							{#if pairingBusy}
								<LoaderCircle class="h-3.5 w-3.5 animate-spin" />
								<span>Rotating...</span>
							{:else}
								<KeyRound class="h-3.5 w-3.5" />
								<span>{pairing ? 'Rotate Token' : 'Generate Pairing Token'}</span>
							{/if}
						</button>
					</div>

					<div class="mt-3 grid gap-2 sm:grid-cols-2">
						<div class="rounded-[6px] border border-[var(--border-subtle)] bg-[#202020] p-2.5">
							<div class="flex items-center justify-between gap-2">
								<span class="text-[10px] font-medium tracking-wide text-[var(--text-muted)] uppercase">
									Local Endpoint
								</span>
								<button
									type="button"
									onclick={() => void copyText('endpoint', effectiveEndpoint, 'Endpoint')}
									class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
								>
									{#if copiedKey === 'endpoint'}
										<Check class="h-3 w-3 text-[var(--status-success)]" />
										<span>Copied</span>
									{:else}
										<Copy class="h-3 w-3" />
										<span>Copy</span>
									{/if}
								</button>
							</div>
							<p class="mt-1 truncate font-mono text-[11px] text-[var(--text-primary)]">
								{effectiveEndpoint}
							</p>
						</div>

						<div class="rounded-[6px] border border-[var(--border-subtle)] bg-[#202020] p-2.5">
							<div class="flex items-center justify-between gap-2">
								<span class="text-[10px] font-medium tracking-wide text-[var(--text-muted)] uppercase">
									{effectiveHeader}
								</span>
								{#if pairing}
									{@const activePairing = pairing}
									<button
										type="button"
										onclick={() => void copyText('token', activePairing.token, 'Pairing token')}
										class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
									>
										{#if copiedKey === 'token'}
											<Check class="h-3 w-3 text-[var(--status-success)]" />
											<span>Copied</span>
										{:else}
											<Copy class="h-3 w-3" />
											<span>Copy</span>
										{/if}
									</button>
								{/if}
							</div>
							<p class="mt-1 truncate font-mono text-[11px] {pairing ? 'text-[var(--accent-primary)]' : 'text-[var(--text-muted)]'}">
								{pairing ? pairing.token : 'Click Generate Pairing Token to reveal'}
							</p>
						</div>
					</div>

					<div class="mt-2.5 rounded-[6px] border border-[var(--border-subtle)] bg-[#1A1A1A] p-2.5">
						<div class="mb-1.5 flex items-center justify-between gap-2">
							<span class="text-[10px] font-medium tracking-wide text-[var(--text-muted)] uppercase">
								MCP / Extension Header Snippet
							</span>
							<button
								type="button"
								onclick={() => void copyText('snippet', mcpSnippet, 'MCP config snippet')}
								class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
							>
								{#if copiedKey === 'snippet'}
									<Check class="h-3 w-3 text-[var(--status-success)]" />
									<span>Copied</span>
								{:else}
									<Copy class="h-3 w-3" />
									<span>Copy JSON</span>
								{/if}
							</button>
						</div>
						<pre class="overflow-x-auto font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">{mcpSnippet}</pre>
					</div>
				</section>

				<section
					aria-labelledby="wasm-section-title"
					class="rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C] p-4"
				>
					<div class="flex flex-wrap items-start justify-between gap-3">
						<div class="space-y-0.5">
							<h3 id="wasm-section-title" class="flex items-center gap-2 text-xs font-semibold text-[var(--text-primary)]">
								<Cpu class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
								<span>Extism WASM Export Plugins</span>
							</h3>
							<p class="text-[11px] leading-relaxed text-[var(--text-secondary)]">
								Run sandboxed WebAssembly course exporters with zero network or filesystem access.
							</p>
						</div>

						<button
							type="button"
							disabled={pluginsLoading}
							onclick={() => void loadPlugins()}
							class="inline-flex h-7 items-center gap-1.5 rounded-[6px] border border-[var(--border-subtle)] bg-[#202020] px-2.5 text-[11px] font-medium text-[var(--text-primary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] disabled:opacity-50"
						>
							<RefreshCw class="h-3 w-3 {pluginsLoading ? 'animate-spin' : ''}" />
							<span>Refresh</span>
						</button>
					</div>

					{#if pluginsError}
						<div
							role="alert"
							class="mt-3 flex items-center gap-2 rounded-[6px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-2.5 py-2 text-xs text-[var(--status-danger)]"
						>
							<TriangleAlert class="h-3.5 w-3.5 shrink-0" />
							<span class="break-words">{pluginsError}</span>
						</div>
					{/if}

					<div class="mt-3 space-y-2">
						{#if pluginsLoading && plugins.length === 0}
							<p class="text-xs text-[var(--text-secondary)]">Loading installed WASM plugins...</p>
						{:else if plugins.length === 0}
							<p class="rounded-[6px] border border-[var(--border-subtle)] bg-[#202020] px-3 py-2.5 text-xs text-[var(--text-secondary)]">
								No WASM plugins available in this runtime.
							</p>
						{:else}
							<div class="grid gap-2 sm:grid-cols-2">
								{#each plugins as plugin (plugin.id)}
									{@const isSelected = selectedPluginId === plugin.id}
									<button
										type="button"
										aria-pressed={isSelected}
										onclick={() => {
											selectedPluginId = plugin.id;
										}}
										class="flex flex-col items-start rounded-[7px] border p-2.5 text-left transition-colors {isSelected
											? 'border-[var(--accent-primary)] bg-[var(--accent-subtle)]'
											: 'border-[var(--border-subtle)] bg-[#202020] hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)]'}"
									>
										<div class="flex w-full items-center justify-between gap-2">
											<span class="truncate text-xs font-semibold text-[var(--text-primary)]">
												{plugin.name}
											</span>
											<span class="shrink-0 rounded bg-white/[0.08] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-secondary)]">
												{plugin.source === 'builtin' ? `v${plugin.version}` : 'user'}
											</span>
										</div>
										<p class="mt-1 line-clamp-2 text-[11px] leading-snug text-[var(--text-secondary)]">
											{plugin.description}
										</p>
										<span class="mt-1.5 font-mono text-[10px] text-[var(--text-muted)]">
											{plugin.id} · {plugin.entrypoint}()
										</span>
									</button>
								{/each}
							</div>
						{/if}

						<div class="flex flex-wrap items-end gap-2 pt-1">
							<div class="min-w-[200px] flex-1 space-y-1">
								<label for="wasm-export-course" class="block text-[11px] font-medium text-[var(--text-secondary)]">
									Target course
								</label>
								<select
									id="wasm-export-course"
									disabled={courses.length === 0}
									value={selectedCourseId !== null ? String(selectedCourseId) : ''}
									onchange={(event) => {
										const parsed = Number.parseInt(event.currentTarget.value, 10);
										selectedCourseId = Number.isSafeInteger(parsed) ? parsed : null;
									}}
									class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[#202020] px-2.5 text-xs text-[var(--text-primary)] focus:border-[var(--accent-primary)] focus:outline-none disabled:opacity-50"
								>
									{#if courses.length === 0}
										<option value="">Sync a course to export</option>
									{:else}
										{#each courses as course (`${course.account_id}-${course.id}`)}
											<option value={String(course.id)}>{course.title}</option>
										{/each}
									{/if}
								</select>
							</div>

							<button
								type="button"
								disabled={!canRunWasmExport}
								onclick={() => void handleRunWasmExport()}
								class="fluent-btn-accent inline-flex h-8 shrink-0 items-center gap-1.5 rounded-[6px] px-3 text-xs font-semibold transition-colors disabled:cursor-not-allowed disabled:opacity-50"
							>
								{#if exportRunning}
									<LoaderCircle class="h-3.5 w-3.5 animate-spin" />
									<span>Exporting...</span>
								{:else}
									<Play class="h-3.5 w-3.5" />
									<span>Run Export</span>
								{/if}
							</button>
						</div>

						{#if exportResult}
							{@const activeExport = exportResult}
							<div class="mt-2 rounded-[6px] border border-[var(--border-subtle)] bg-[#1A1A1A] p-3">
								<div class="flex flex-wrap items-center justify-between gap-2">
									<div class="min-w-0">
										<p class="text-[11px] font-semibold text-[var(--text-primary)]">
											Export Preview ({activeExport.plugin_id})
										</p>
										{#if activeExport.saved_path}
											<p class="truncate font-mono text-[10px] text-[var(--text-muted)]" title={activeExport.saved_path}>
												Saved: {activeExport.saved_path}
											</p>
										{/if}
									</div>

									<button
										type="button"
										onclick={() => void copyText('wasm-md', activeExport.content, 'Exported Markdown')}
										class="inline-flex h-6 shrink-0 items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-[#2C2C2C] px-2 text-[11px] text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-hover)]"
									>
										{#if copiedKey === 'wasm-md'}
											<Check class="h-3 w-3 text-[var(--status-success)]" />
											<span>Copied</span>
										{:else}
											<Copy class="h-3 w-3" />
											<span>Copy Markdown</span>
										{/if}
									</button>
								</div>

								<pre class="mt-2 max-h-44 overflow-auto rounded bg-[#141414] p-2.5 font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">{activeExport.content}</pre>
							</div>
						{/if}
					</div>
				</section>

				<section
					aria-labelledby="discord-section-title"
					class="rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C] p-4"
				>
					<div class="flex items-center justify-between gap-3">
						<div class="space-y-0.5">
							<h3 id="discord-section-title" class="flex items-center gap-2 text-xs font-semibold text-[var(--text-primary)]">
								<Radio class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
								<span>Discord Rich Presence (Opt-in)</span>
							</h3>
							<p class="text-[11px] text-[var(--text-secondary)]">
								Broadcast active course and lesson titles to your local Discord desktop client.
							</p>
						</div>

						<button
							type="button"
							role="switch"
							aria-checked={discordStatus.enabled}
							disabled={discordBusy}
							onclick={() => void handleToggleDiscord()}
							aria-label="Toggle Discord Rich Presence"
							class="relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors disabled:opacity-50 {discordStatus.enabled
								? 'border-[var(--accent-primary)] bg-[var(--accent-primary)]'
								: 'border-[var(--border-strong)] bg-[#202020]'}"
						>
							<span
								class="inline-block h-3.5 w-3.5 transform rounded-full transition-transform {discordStatus.enabled
									? 'translate-x-4 bg-[#101418]'
									: 'translate-x-0.5 bg-[var(--text-secondary)]'}"
							></span>
						</button>
					</div>

					<div class="mt-2.5 flex items-center gap-2 text-[11px]">
						<span
							class="inline-flex items-center gap-1.5 rounded-[5px] border px-2 py-0.5 font-medium {discordStatus.connected
								? 'border-[#6CCB5F]/35 bg-[#6CCB5F]/12 text-[var(--status-success)]'
								: discordStatus.enabled
									? 'border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] text-[var(--status-warning)]'
									: 'border-[var(--border-subtle)] bg-[#202020] text-[var(--text-secondary)]'}"
						>
							<span
								class="h-1.5 w-1.5 rounded-full {discordStatus.connected
									? 'bg-[var(--status-success)]'
									: discordStatus.enabled
										? 'bg-[var(--status-warning)]'
										: 'bg-[var(--text-muted)]'}"
							></span>
							{#if discordStatus.connected}
								Enabled · Connected to Discord
							{:else if discordStatus.enabled}
								Enabled · Waiting for Discord client
							{:else}
								Disabled (off by default)
							{/if}
						</span>
					</div>
				</section>

				<section
					aria-labelledby="startup-section-title"
					class="rounded-[8px] border border-[var(--border-subtle)] bg-[#2C2C2C] p-4"
				>
					<div class="flex items-center justify-between gap-3">
						<div class="space-y-0.5">
							<h3 id="startup-section-title" class="flex items-center gap-2 text-xs font-semibold text-[var(--text-primary)]">
								<SlidersHorizontal class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
								<span>Startup &amp; System Tray</span>
							</h3>
							<p class="text-[11px] text-[var(--text-secondary)]">
								Start minimized to the Windows system tray after WebView2 initialization completes.
							</p>
						</div>

						<button
							type="button"
							role="switch"
							aria-checked={startMinimizedToTray}
							disabled={startupLoading || startupSaving}
							onclick={() => void handleToggleStartMinimized()}
							aria-label="Start minimized to system tray"
							class="relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors disabled:opacity-50 {startMinimizedToTray
								? 'border-[var(--accent-primary)] bg-[var(--accent-primary)]'
								: 'border-[var(--border-strong)] bg-[#202020]'}"
						>
							<span
								class="inline-block h-3.5 w-3.5 transform rounded-full transition-transform {startMinimizedToTray
									? 'translate-x-4 bg-[#101418]'
									: 'translate-x-0.5 bg-[var(--text-secondary)]'}"
							></span>
						</button>
					</div>
				</section>
			</div>
		</div>
	</div>
{/if}
