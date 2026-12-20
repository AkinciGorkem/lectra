import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mount, tick, unmount } from 'svelte';
import AccountSwitcher from '../components/library/AccountSwitcher.svelte';
import LibraryView from '../components/library/LibraryView.svelte';
import { AccountsStore } from './accounts.svelte';
import { LibraryStore } from './library.svelte';
import { OverlayStore } from './overlay.svelte';
import type { OpenLoginWebviewArgs } from '../ipc';
import type { AccountDto, CourseCurriculumDto, CourseFilterDto, CourseSummaryDto, SyncProgress } from '../types';

const ipc = vi.hoisted(() => ({
	listAccounts: vi.fn<() => Promise<AccountDto[]>>(),
	openLoginWebview: vi.fn<(args: OpenLoginWebviewArgs) => Promise<AccountDto>>(),
	removeAccount: vi.fn<(id: string) => Promise<void>>(),
	syncAccountLibrary: vi.fn<(id: string, onProgress: (progress: SyncProgress) => void) => Promise<SyncProgress>>(),
	queryCourses: vi.fn<(filter: CourseFilterDto) => Promise<CourseSummaryDto[]>>(),
	getCourseCurriculum: vi.fn<(id: number, owner: string) => Promise<CourseCurriculumDto>>(),
	setChildPlayerVisibility: vi.fn<(visible: boolean) => Promise<void>>()
}));
vi.mock('@tauri-apps/api/core', () => ({ isTauri: () => true }));
vi.mock('../ipc', () => ipc);

function account(id: string, label: string): AccountDto {
	return { id, label, account_type: 'personal', portal_subdomain: 'www', keyring_service_key: `key:${id}`, last_sync_at: null };
}

function course(owner: string, title: string): CourseSummaryDto {
	return {
		id: 1, account_id: owner, title, instructor_name: null, thumbnail_url: null, total_duration_sec: 180,
		avg_rating: 4.8, completion_ratio: 0, is_drm_flagged: false, local_vault_encrypted: false,
		local_storage_path: null, roadmap_order: null, last_accessed_at: null, total_lectures: 0,
		completed_lectures: 0, offline_lectures: 0, missing_files_count: 0, is_listed: true
	};
}

function progress(account_id: string, stage: string): SyncProgress {
	return { account_id, stage, courses_synced: stage === 'completed' ? 1 : 0, total_courses: 1,
		lectures_synced: 0, current_course_title: null, message: stage };
}

const cleanup: (() => Promise<void>)[] = [];

beforeEach(() => {
	vi.resetAllMocks();
	ipc.listAccounts.mockResolvedValue([]);
	ipc.queryCourses.mockResolvedValue([]);
	ipc.setChildPlayerVisibility.mockResolvedValue(undefined);
});

afterEach(async () => {
	for (const dispose of cleanup.splice(0).reverse()) await dispose();
	document.body.replaceChildren();
	vi.useRealTimers();
});

async function surface() {
	const overlayStore = new OverlayStore();
	const libraryStore = new LibraryStore(overlayStore);
	const accountsStore = new AccountsStore(libraryStore);
	const stores = { accountsStore, libraryStore };
	const controls = document.createElement('div');
	const grid = document.createElement('div');
	document.body.append(controls, grid);
	const header = mount(AccountSwitcher, { target: controls, props: {
		...stores,
		onOverlayChange(open) {
			if (open) overlayStore.openOverlay('account-modal');
			else overlayStore.closeOverlay('account-modal');
		}
	} });
	let library = mount(LibraryView, { target: grid, props: stores });
	cleanup.push(async () => { await unmount(library); await unmount(header); });
	async function activate(id: string) {
		accountsStore.selectAccount(id);
		libraryStore.activateAccount(id);
		await unmount(library);
		library = mount(LibraryView, { target: grid, props: stores });
		await tick();
	}
	async function settle() {
		await tick();
		await tick();
	}
	await settle();
	return { accountsStore, libraryStore, overlayStore, controls, grid, activate, settle };
}

function button(root: HTMLElement, label: string): HTMLButtonElement {
	const element = [...root.querySelectorAll('button')].find((node) => node.textContent?.trim() === label);
	if (!element) throw new Error(`Button not found: ${label}`);
	return element;
}

function input(element: HTMLInputElement, value: string) {
	element.value = value;
	element.dispatchEvent(new Event('input', { bubbles: true }));
}

function submit(root: HTMLElement) {
	root.querySelector('form')?.dispatchEvent(new SubmitEvent('submit', { bubbles: true, cancelable: true }));
}

describe('account-to-library workspace', () => {
	it('keeps sign-in pending, recovers from closing the native window, and respects another overlay', async () => {
		const ui = await surface();
		const login = Promise.withResolvers<AccountDto>();
		ipc.openLoginWebview.mockReturnValue(login.promise);
		ui.overlayStore.openOverlay('command-palette');
		button(ui.controls, 'Add Account').click();
		await ui.settle();
		input(ui.controls.querySelector<HTMLInputElement>('#account-label-input')!, 'Work');
		submit(ui.controls);
		submit(ui.controls);
		await ui.settle();
		expect(ui.controls.textContent).toContain('close the sign-in window to cancel');
		expect(ui.controls.querySelector<HTMLInputElement>('#account-label-input')?.disabled).toBe(true);
		expect(ui.controls.querySelectorAll('[role=tab]')).toHaveLength(0);
		expect(ipc.openLoginWebview).toHaveBeenCalledTimes(1);
		login.reject({ code: 'CANCELLED', message: 'Operation cancelled' });
		await ui.settle();
		expect(ui.controls.querySelector('[role=dialog] [role=alert]')?.textContent).toContain('Operation cancelled');
		expect(button(ui.controls, 'Open Sign-In Window').disabled).toBe(false);
		button(ui.controls, 'Cancel').click();
		await ui.settle();
		expect(ui.controls.querySelector('[role=dialog]')).toBeNull();
		expect(ui.overlayStore.hasActiveOverlay).toBe(true);
		expect(ipc.setChildPlayerVisibility.mock.calls).toEqual([[false]]);
		ui.overlayStore.closeOverlay('command-palette');
		await ui.settle();
		expect(ipc.setChildPlayerVisibility.mock.calls).toEqual([[false], [true]]);
		expect(ipc.syncAccountLibrary).not.toHaveBeenCalled();
	});

	it('ignores a stale account list, shows committed summaries early, and completes without a final channel message', async () => {
		const ui = await surface();
		const newAccount = account('new', 'New account');
		const stale = Promise.withResolvers<AccountDto[]>();
		const run = Promise.withResolvers<SyncProgress>();
		ipc.listAccounts.mockReturnValueOnce(stale.promise).mockResolvedValue([newAccount]);
		ipc.openLoginWebview.mockResolvedValue(newAccount);
		ipc.syncAccountLibrary.mockReturnValue(run.promise);
		const loading = ui.accountsStore.loadAccounts();
		button(ui.controls, 'Add Account').click();
		await ui.settle();
		input(ui.controls.querySelector<HTMLInputElement>('#account-label-input')!, newAccount.label);
		submit(ui.controls);
		await ui.settle();
		expect(ui.libraryStore.activeView).toBe('library');
		expect(ui.controls.querySelector('[role=dialog]')).toBeNull();
		expect(ui.controls.querySelector('[role=tab][aria-selected=true]')?.textContent).toContain(newAccount.label);
		stale.resolve([account('stale', 'Stale account')]);
		await loading;
		await ui.activate('new');
		expect(ui.controls.textContent).not.toContain('Stale account');
		expect(ipc.syncAccountLibrary).toHaveBeenCalledTimes(1);
		const channel = ipc.syncAccountLibrary.mock.calls[0]![1];
		ipc.queryCourses.mockResolvedValue([course('new', 'Visible before curriculum')]);
		channel(progress('new', 'courses_ready'));
		await ui.settle();
		expect(ui.grid.textContent).toContain('Visible before curriculum');
		expect(ui.controls.textContent).toContain('Courses loaded');
		run.resolve(progress('new', 'completed'));
		await ui.settle();
		channel(progress('new', 'syncing_curriculum'));
		await ui.settle();
		expect(ui.controls.textContent).toContain('Sync complete');
		expect(ui.controls.textContent).not.toContain('Syncing curriculum');
		expect(ipc.queryCourses.mock.calls.map(([filter]) => filter.account_id)).toEqual(['new', 'new', 'new']);
	});

	it('refreshes committed curricula after failure without resetting the active filters', async () => {
		vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
		const ui = await surface();
		const owner = account('a', 'Active account');
		ipc.listAccounts.mockResolvedValue([owner]);
		const prior = course('a', 'Existing course');
		const updated = course('a', 'Partially refreshed course');
		ipc.queryCourses.mockResolvedValue([prior]);
		ipc.getCourseCurriculum.mockResolvedValue({ course: prior, sections: [] });
		const work = Promise.withResolvers<SyncProgress>();
		ipc.syncAccountLibrary.mockReturnValue(work.promise);
		await ui.accountsStore.loadAccounts();
		await ui.activate('a');
		ui.libraryStore.setView('library');
		await ui.libraryStore.selectCourse(prior.id, 'a', false);
		ui.libraryStore.setFilter({ min_rating: 4.5 });
		input(ui.grid.querySelector<HTMLInputElement>('input[type=search]')!, 'course');
		await vi.advanceTimersByTimeAsync(150);
		await ui.settle();
		const sync = vi.spyOn(ui.accountsStore, 'syncAccount');
		button(ui.controls, 'Sync Now').click();
		await ui.settle();
		ipc.queryCourses.mockResolvedValue([updated]);
		ipc.getCourseCurriculum.mockResolvedValue({ course: updated, sections: [] });
		work.reject({ code: 'SYNC', message: 'Incomplete sync: 1 curriculum failed.' });
		await sync.mock.results[0]?.value;
		await ui.settle();
		expect(ui.grid.textContent).toContain('Partially refreshed course');
		expect(ui.libraryStore.curriculum?.course.title).toBe(updated.title);
		expect(ui.libraryStore.activeView).toBe('library');
		expect(ui.grid.querySelector<HTMLInputElement>('input[type=search]')?.value).toBe('course');
		expect(ipc.queryCourses.mock.lastCall?.[0]).toMatchObject({ account_id: 'a', search: 'course', min_rating: 4.5 });
		expect(ui.controls.querySelector('[role=status]')).toBeNull();
		expect(button(ui.controls, 'Retry sync').disabled).toBe(false);
	});

	it('does not refresh or reselect A after B is active, and routes retry and reconnect to A', async () => {
		vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
		const ui = await surface();
		const a = account('a', 'Account A');
		const b = account('b', 'Account B');
		const failing = Promise.withResolvers<SyncProgress>();
		const challenge = Promise.withResolvers<SyncProgress>();
		const retry = Promise.withResolvers<SyncProgress>();
		ipc.listAccounts.mockResolvedValue([a, b]);
		ipc.queryCourses.mockImplementation(async (filter) => filter.search ? [] : [course(filter.account_id!, filter.account_id === 'a' ? 'A course' : 'B course')]);
		ipc.syncAccountLibrary.mockReturnValueOnce(failing.promise).mockReturnValueOnce(challenge.promise).mockReturnValueOnce(retry.promise);
		await ui.accountsStore.loadAccounts();
		await ui.activate('a');
		ui.libraryStore.setFilter({ search: 'old filter', drm_only: true, min_rating: 4.5 });
		input(ui.grid.querySelector<HTMLInputElement>('input[type=search]')!, 'stale debounce');
		button(ui.controls, 'Sync Now').click();
		await ui.settle();
		const aChannel = ipc.syncAccountLibrary.mock.calls[0]![1];
		aChannel(progress('a', 'fetching_courses'));
		const bTab = [...ui.controls.querySelectorAll<HTMLButtonElement>('[role=tab]')].find((tab) => tab.textContent?.includes(b.label));
		bTab?.click();
		expect(ui.accountsStore.activeAccountId).toBe('b');
		await ui.activate('b');
		await vi.advanceTimersByTimeAsync(150);
		const reads = ipc.queryCourses.mock.calls.length;
		aChannel(progress('a', 'courses_ready'));
		failing.reject({ code: 'SYNC', message: 'Incomplete sync: 1 curriculum failed.' });
		await ui.settle();
		aChannel(progress('a', 'completed'));
		await ui.settle();
		expect(ui.grid.textContent).toContain('B course');
		expect(ui.grid.querySelector<HTMLInputElement>('input[type=search]')?.value).toBe('');
		expect(ui.controls.querySelector('[role=alert]')?.textContent).toContain('Account A: Incomplete sync');
		expect(ui.controls.querySelector('[role=status]')).toBeNull();
		expect(ipc.queryCourses.mock.calls).toHaveLength(reads);
		button(ui.controls, 'Retry sync').click();
		await ui.settle();
		challenge.reject({ code: 'SESSION_OR_CLOUDFLARE_CHALLENGE', message: 'Session expired' });
		await ui.settle();
		expect(ui.controls.textContent).toContain('Complete the check in the sign-in window');
		ipc.openLoginWebview.mockResolvedValue(a);
		button(ui.controls, 'Sign in again').click();
		await ui.settle();
		expect(ui.controls.querySelector('[role=dialog]')?.textContent).toContain('Sign in to the same account');
		expect(ui.controls.querySelector<HTMLInputElement>('#account-label-input')?.disabled).toBe(true);
		submit(ui.controls);
		await ui.settle();
		expect(ipc.openLoginWebview.mock.lastCall?.[0].accountId).toBe('a');
		expect(ui.controls.querySelectorAll('[role=tab]')).toHaveLength(2);
		expect(ui.controls.querySelector('[role=tab][aria-selected=true]')?.textContent).toContain('Account A');
		expect(ui.libraryStore.activeView).toBe('workspace');
		expect(ipc.syncAccountLibrary.mock.calls.map(([owner]) => owner)).toEqual(['a', 'a', 'a']);
		retry.resolve(progress('a', 'completed'));
		await ui.settle();
	});
});
