import { mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import DownloadsDrawer from '../components/downloads/DownloadsDrawer.svelte';
import { accountsStore } from './accounts.svelte';
import { downloadsStore } from './downloads.svelte';
import type * as commands from '../ipc';

const ipc = vi.hoisted(() => ({
	enqueueDownload: vi.fn<typeof commands.enqueueDownload>(),
	auditMissingOfflineFiles: vi.fn<typeof commands.auditMissingOfflineFiles>(),
	toggleCourseVaultEncryption: vi.fn<typeof commands.toggleCourseVaultEncryption>()
}));
vi.mock('../ipc', () => ipc);
vi.mock('@tauri-apps/api/core', () => ({ isTauri: () => true }));
vi.mock('./overlay.svelte', () => ({ overlayStore: {
	openOverlay() {}, closeOverlay() {}
} }));

let root: HTMLDivElement;
let dispose: () => Promise<void>;

beforeEach(async () => {
	vi.resetAllMocks();
	accountsStore.activeAccountId = 'qa-owner';
	downloadsStore.dismissError();
	downloadsStore.dismissStatus();
	downloadsStore.auditReport = null;
	downloadsStore.lastVaultReport = null;
	downloadsStore.openDrawer();
	root = document.createElement('div');
	document.body.append(root);
	const drawer = mount(DownloadsDrawer, { target: root });
	dispose = () => unmount(drawer);
	await tick();
});

afterEach(async () => {
	await dispose();
	root.remove();
	accountsStore.activeAccountId = null;
});

function input(id: string): HTMLInputElement {
	const field = root.querySelector(`#${id}`);
	if (!(field instanceof HTMLInputElement)) throw new Error(`Missing input ${id}`);
	return field;
}

function enter(id: string, value: string) {
	const field = input(id);
	field.value = value;
	field.dispatchEvent(new Event('input', { bubbles: true }));
}

async function click(label: string) {
	const button = [...root.querySelectorAll('button')].find((item) => item.textContent?.trim() === label);
	if (!button) throw new Error(`Missing button ${label}`);
	button.click();
	await tick();
	await tick();
}

const invalidIds = ['0', '+1', '-1', '1.5', '1e2', '101abc', '9007199254740992'];

it('enqueues the selected range for the active owner and rejects invalid or cleared IDs', async () => {
	ipc.enqueueDownload.mockResolvedValue([4321]);
	enter('enqueue-course-id', ' 101 ');
	enter('enqueue-section-range', ' 2, 4 ');
	await click('Enqueue Sections');
	expect(ipc.enqueueDownload).toHaveBeenCalledWith(expect.objectContaining({ course_id: 101, account_id: 'qa-owner', section_range: '2, 4' }));
	expect(root.textContent).toContain('Queued 1 lecture from course #101.');
	expect(input('enqueue-section-range').value).toBe('');
	enter('enqueue-section-range', '2');
	for (const id of ['', '  ', ...invalidIds]) {
		enter('enqueue-course-id', id);
		await click('Enqueue Sections');
		expect(root.textContent).toContain('Enter a positive numeric Course ID.');
	}
	expect(ipc.enqueueDownload).toHaveBeenCalledTimes(1);
});

it('follows account switches unless an explicit owner is entered, and never reuses a removed default', async () => {
	ipc.enqueueDownload.mockResolvedValue([4321]);
	enter('enqueue-course-id', '101');

	async function enqueue() {
		enter('enqueue-section-range', '2');
		await click('Enqueue Sections');
	}

	accountsStore.activeAccountId = 'second-owner';
	await tick();
	expect(input('enqueue-account-id').placeholder).toBe('second-owner');
	await enqueue();

	enter('enqueue-account-id', '  explicit-owner  ');
	accountsStore.activeAccountId = 'third-owner';
	await tick();
	await enqueue();

	enter('enqueue-account-id', '');
	await enqueue();

	accountsStore.activeAccountId = null;
	await enqueue();
	expect(root.textContent).toContain('Connect or specify an Account ID before enqueuing.');
	expect(ipc.enqueueDownload.mock.calls.map(([request]) => request.account_id)).toEqual([
		'second-owner',
		'explicit-owner',
		'third-owner'
	]);
});

it('audits all on blank or cleared input and shows filtered results', async () => {
	ipc.auditMissingOfflineFiles.mockResolvedValue({ checked_lectures: 3, missing_lecture_ids: [4321], recovered_lecture_ids: [] });
	await click('Settings & Storage');
	await click('Audit Missing Files');
	enter('audit-course-id', '101');
	await click('Audit Missing Files');
	expect(root.textContent).toContain('Audit checked 3 lectures: 1 missing, 0 recovered.');
	expect(root.textContent).toMatch(/Checked\s+3\s+Missing\s+1\s+Recovered\s+0/);
	for (const id of invalidIds) {
		enter('audit-course-id', id);
		await click('Audit Missing Files');
		expect(root.textContent).toContain('Audit Course ID filter must be a positive integer or blank.');
	}
	enter('audit-course-id', '  ');
	await click('Audit Missing Files');
	enter('audit-course-id', '');
	await click('Audit Missing Files');
	expect(ipc.auditMissingOfflineFiles.mock.calls).toEqual([[undefined], [101], [undefined], [undefined]]);
});

it('keeps the vault passphrase on validation or IPC errors and clears it on success', async () => {
	const passphrase = 'temporary passphrase';
	ipc.toggleCourseVaultEncryption.mockRejectedValueOnce(new Error('Vault rejected passphrase'));
	ipc.toggleCourseVaultEncryption.mockResolvedValueOnce({ course_id: 101, encrypted: true, files_processed: 1 });
	await click('Course Vault');
	enter('vault-passphrase', passphrase);
	for (const id of ['', '  ', ...invalidIds]) {
		enter('vault-course-id', id);
		await click('Encrypt / Decrypt Vault');
		expect(root.textContent).toContain('Enter a positive numeric Course ID.');
	}
	expect(ipc.toggleCourseVaultEncryption).not.toHaveBeenCalled();
	enter('vault-course-id', '101');
	await click('Encrypt / Decrypt Vault');
	expect(root.textContent).toContain('Vault rejected passphrase');
	expect(input('vault-passphrase').value).toBe(passphrase);
	await click('Encrypt / Decrypt Vault');
	expect(ipc.toggleCourseVaultEncryption.mock.calls).toEqual([[101, passphrase], [101, passphrase]]);
	expect(root.textContent).toContain('Encrypted course #101 vault (1 files processed).');
	expect(input('vault-passphrase').value).toBe('');
});
