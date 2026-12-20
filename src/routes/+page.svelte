<script lang="ts">
	import { isTauri } from '@tauri-apps/api/core';
	import { emit, emitTo, type UnlistenFn } from '@tauri-apps/api/event';
	import { getCurrentWebview } from '@tauri-apps/api/webview';
	import { tick, untrack } from 'svelte';
	import AnalyticsPanel from '../lib/components/analytics/AnalyticsPanel.svelte';
	import CommandPalette from '../lib/components/command-palette/CommandPalette.svelte';
	import ToastHost from '../lib/components/common/ToastHost.svelte';
	import DownloadsDrawer from '../lib/components/downloads/DownloadsDrawer.svelte';
	import EcosystemSettingsModal from '../lib/components/ecosystem/EcosystemSettingsModal.svelte';
	import AccountSwitcher from '../lib/components/library/AccountSwitcher.svelte';
	import LibraryView from '../lib/components/library/LibraryView.svelte';
	import PlayerStage from '../lib/components/player/PlayerStage.svelte';
	import ActivityRail from '../lib/components/sidebar/ActivityRail.svelte';
	import CurriculumSidebar from '../lib/components/sidebar/CurriculumSidebar.svelte';
	import PomodoroWidget from '../lib/components/titlebar/PomodoroWidget.svelte';
	import Titlebar from '../lib/components/titlebar/Titlebar.svelte';
	import WorkspacePane from '../lib/components/workspace/WorkspacePane.svelte';
	import {
		CLIPBOARD_COURSE_URL_EVENT,
		HANDOFF_COURSE_URL_EVENT,
		PIP_READY_EVENT,
		PIP_STATE_EVENT,
		PIP_SYNC_EVENT,
		SHORTCUT_LOCK_CHANGED_EVENT,
		SMTC_COMMAND_EVENT,
		TRAY_TOGGLE_DOWNLOADS_EVENT,
		TRAY_TOGGLE_PIP_EVENT,
		WEBVIEW_READY_EVENT,
		getWindowBackdropStatus,
		resolveHandoffLecture,
		setShortcutLock,
		togglePipMode
	} from '../lib/ipc';
	import { accountsStore } from '../lib/state/accounts.svelte';
	import { downloadsStore } from '../lib/state/downloads.svelte';
	import { libraryStore } from '../lib/state/library.svelte';
	import { overlayStore } from '../lib/state/overlay.svelte';
	import { playerStore } from '../lib/state/player.svelte';
	import { toastStore } from '../lib/state/toasts.svelte';
	import {
		formatAppError,
		type ActiveSubtitlesSnapshot,
		type BackdropStatus,
		type CourseSummaryDto,
		type HandoffEventPayload,
		type LogicalRect,
		type ParsedHandoffUrl,
		type PipPlaybackSnapshot,
		type SmtcCommand
	} from '../lib/types';

	const FALLBACK_BACKDROP: BackdropStatus = {
		mica_applied: false,
		fallback_hex: '#292929'
	};
	const DEFAULT_STAGE_RECT: LogicalRect = { x: 0, y: 0, width: 800, height: 450 };

	let backdrop = $state<BackdropStatus>(FALLBACK_BACKDROP);
	let shortcutLocked = $state(false);
	let pipActive = $state(false);
	let paletteOpen = $state(false);
	let settingsOpen = $state(false);
	let activeSubtitles = $state<ActiveSubtitlesSnapshot>({
		primaryText: null,
		secondaryText: null,
		primaryLang: 'EN',
		secondaryLang: undefined
	});
	let accountsReady = $state(false);
	let analyticsRefreshTick = $state(0);

	const backdropClass = $derived(backdrop.mica_applied ? 'mica-active' : 'mica-fallback');
	const workspaceLabel = $derived(
		libraryStore.selectedCourse?.title ?? accountsStore.activeAccount?.label ?? 'Workspace'
	);
	const activePomodoroCourseId = $derived(
		playerStore.mounted?.course_id ?? libraryStore.selectedCourseId ?? 0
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

	function slugifyTitle(title: string): string {
		return title
			.toLowerCase()
			.replace(/[^a-z0-9]+/g, '-')
			.replace(/^-+|-+$/g, '');
	}

	function findCourseBySlug(
		courses: CourseSummaryDto[],
		accountId: string,
		slug: string | null
	): CourseSummaryDto | null {
		if (!slug) {
			return null;
		}
		if (slug.startsWith('draft/')) {
			const id = slug.slice('draft/'.length);
			return courses.find((course) => course.account_id === accountId && String(course.id) === id) ?? null;
		}
		const normalized = slugifyTitle(slug);
		if (!normalized) {
			return null;
		}
		const exact = courses.find(
			(course) => course.account_id === accountId && slugifyTitle(course.title) === normalized
		);
		if (exact) {
			return exact;
		}
		if (normalized.length < 3) {
			return null;
		}
		return (
			courses.find((course) => {
				if (course.account_id !== accountId) {
					return false;
				}
				const candidate = slugifyTitle(course.title);
				return candidate.includes(normalized) || normalized.includes(candidate);
			}) ?? null
		);
	}

	let handoffRequestId = 0;

	async function openHandoffTarget(payload: HandoffEventPayload): Promise<void> {
		const requestId = ++handoffRequestId;
		const accountId = accountsStore.activeAccountId;
		let selectedCourseId = libraryStore.selectedCourseId;
		let selectedAccountId = libraryStore.selectedAccountId;
		const isCurrent = () =>
			requestId === handoffRequestId &&
			accountsStore.activeAccountId === accountId &&
			libraryStore.selectedCourseId === selectedCourseId &&
			libraryStore.selectedAccountId === selectedAccountId;

		libraryStore.setView('workspace');
		libraryStore.setSidebarOpen(true);

		let courses = libraryStore.courses;
		if (
			accountId !== null &&
			libraryStore.filter.account_id === accountId &&
			!courses.some((course) => course.account_id === accountId)
		) {
			courses = await libraryStore.loadCourses();
			if (!isCurrent()) {
				return;
			}
		}
		const matchedCourse =
			accountId === null ? null : findCourseBySlug(courses, accountId, payload.course_slug);

		if (
			matchedCourse &&
			(selectedCourseId !== matchedCourse.id || selectedAccountId !== matchedCourse.account_id)
		) {
			selectedCourseId = matchedCourse.id;
			selectedAccountId = matchedCourse.account_id;
			await libraryStore.selectCourse(matchedCourse.id, matchedCourse.account_id, true);
			if (!isCurrent()) {
				return;
			}
		}

		await tick();
		if (!isCurrent()) {
			return;
		}

		if (payload.lecture_id !== null && payload.lecture_id > 0) {
			const localId =
				accountId === null
					? null
					: await resolveHandoffLecture(accountId, payload.lecture_id).catch(() => null);
			if (!isCurrent()) {
				return;
			}

			if (localId !== null) {
				const mounted = await playerStore.mountLecture(localId, measureStageRect());
				if (!isCurrent()) {
					return;
				}
				if (mounted) {
					if (selectedCourseId !== mounted.course_id || selectedAccountId !== accountId) {
						const ownerCourse = courses.find(
							(course) => course.account_id === accountId && course.id === mounted.course_id
						);
						if (ownerCourse) {
							void libraryStore.selectCourse(ownerCourse.id, ownerCourse.account_id, true);
						}
					}
					toastStore.success('Opened lecture in Workspace', mounted.title);
					return;
				}
				playerStore.dismissError();
			}
			if (matchedCourse) {
				toastStore.info(
					'Opened course in Workspace',
					`Lecture #${payload.lecture_id} is not synced locally yet; opened ${matchedCourse.title}.`
				);
				return;
			}
			toastStore.warning(
				'Lecture not in local library',
				`${payload.title ?? payload.course_slug ?? `Lecture #${payload.lecture_id}`} is not synced yet. Click Sync Now to import it.`
			);
			return;
		}

		if (matchedCourse) {
			toastStore.success('Opened course in Workspace', matchedCourse.title);
			return;
		}

		toastStore.info(
			'Course not found in local library',
			`${payload.title ?? payload.course_slug ?? payload.url} is not synced yet. Click Sync Now to import it.`
		);
	}

	async function handleSmtcNavigation(command: SmtcCommand): Promise<void> {
		if (command !== 'next' && command !== 'previous') {
			return;
		}
		const curriculum = libraryStore.curriculum;
		if (!curriculum) {
			return;
		}
		const playableLectures = curriculum.sections
			.filter((section) => !section.is_pruned)
			.flatMap((section) => section.lectures);
		if (playableLectures.length === 0) {
			return;
		}

		const currentLectureId = playerStore.mounted?.lecture_id ?? null;
		const currentIndex =
			currentLectureId === null
				? -1
				: playableLectures.findIndex((lecture) => lecture.id === currentLectureId);

		const targetIndex =
			currentIndex === -1
				? command === 'next'
					? 0
					: playableLectures.length - 1
				: command === 'next'
					? currentIndex + 1
					: currentIndex - 1;

		const targetLecture = playableLectures[targetIndex];
		if (!targetLecture) {
			toastStore.info(
				command === 'next' ? 'Reached end of course' : 'Already at first lecture',
				curriculum.course.title
			);
			return;
		}

		if (libraryStore.activeView !== 'workspace') {
			libraryStore.setView('workspace');
		}
		await tick();
		await playerStore.mountLecture(targetLecture.id, measureStageRect());
	}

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
			void getCurrentWebview().listen<T>(eventName, (event) => {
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
			await accountsStore.loadAccounts();
			if (active) accountsReady = true;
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
		registerListener<HandoffEventPayload>(HANDOFF_COURSE_URL_EVENT, (payload) => {
			void openHandoffTarget(payload);
		});
		registerListener<ParsedHandoffUrl>(CLIPBOARD_COURSE_URL_EVENT, (payload) => {
			const label = payload.course_slug
				? payload.lecture_id
					? `${payload.course_slug} · Lecture #${payload.lecture_id}`
					: payload.course_slug
				: payload.normalized_url;
			toastStore.info('Udemy course URL copied', label, {
				label: 'Open in Workspace',
				onClick: () =>
					openHandoffTarget({
						url: payload.normalized_url,
						title: null,
						course_slug: payload.course_slug,
						lecture_id: payload.lecture_id
					})
			});
		});
		registerListener<SmtcCommand>(SMTC_COMMAND_EVENT, (command) => {
			void handleSmtcNavigation(command);
		});

		void initializeWorkspace();
		void downloadsStore.init();
		void getWindowBackdropStatus().then(
			(status) => { if (active) backdrop = status; },
			() => { if (active) backdrop = FALLBACK_BACKDROP; }
		);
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
		untrack(() => libraryStore.activateAccount(accountId));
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
		} catch (err: unknown) {
			shortcutLocked = !nextLocked;
			toastStore.error('Shortcut lock failed', formatAppError(err));
		}
	}

	async function handleTogglePip(nextEnabled = !pipActive): Promise<void> {
		if (!isTauri()) {
			pipActive = nextEnabled;
			return;
		}
		try {
			pipActive = await togglePipMode(nextEnabled);
		} catch (err: unknown) {
			toastStore.error('Mini PiP toggle failed', formatAppError(err));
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
	>
		{#snippet pomodoro()}
			<PomodoroWidget
				courseId={activePomodoroCourseId}
				onPomodoroCompleted={() => {
					analyticsRefreshTick += 1;
				}}
			/>
		{/snippet}
	</Titlebar>

	<CommandPalette
		open={paletteOpen}
		onClose={() => {
			paletteOpen = false;
		}}
	/>

	<DownloadsDrawer />

	<EcosystemSettingsModal
		open={settingsOpen}
		onClose={() => {
			settingsOpen = false;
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

	<main class="flex min-h-0 flex-1 overflow-hidden">
		<ActivityRail
			{settingsOpen}
			onOpenSettings={() => {
				settingsOpen = !settingsOpen;
			}}
		/>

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
			{#key libraryStore.filter.account_id}
				<LibraryView />
			{/key}
		{:else}
			<AnalyticsPanel refreshTick={analyticsRefreshTick} />
		{/if}
	</main>

	<ToastHost />
</div>
