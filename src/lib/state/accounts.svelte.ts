import { isTauri } from '@tauri-apps/api/core';
import { listAccounts, openLoginWebview, removeAccount, syncAccountLibrary } from '../ipc';
import {
	SESSION_OR_CLOUDFLARE_CHALLENGE_CODE,
	formatAppError,
	isAppErrorPayload,
	type AccountDto,
	type AccountType,
	type SyncProgress
} from '../types';
import { libraryStore, type LibraryStore } from './library.svelte';

export class AccountsStore {
	accounts = $state<AccountDto[]>([]);
	activeAccountId = $state<string | null>(null);
	activeAccount = $derived(this.accounts.find((account) => account.id === this.activeAccountId) ?? null);
	loading = $state(false);
	signingIn = $state(false);
	removing = $state(false);
	syncingAccountId = $state<string | null>(null);
	syncing = $derived(this.syncingAccountId !== null);
	busy = $derived(this.signingIn || this.removing || this.syncing);
	syncProgress = $state<SyncProgress | null>(null);
	errorAccountId = $state<string | null>(null);
	errorMessage = $state<string | null>(null);
	errorCode = $state<string | null>(null);
	isSessionChallengeError = $derived(this.errorCode === SESSION_OR_CLOUDFLARE_CHALLENGE_CODE);

	private listRequestId = 0;
	private syncRunId = 0;

	constructor(private readonly library: LibraryStore = libraryStore) {}

	private setError(err: unknown, accountId: string | null): void {
		this.errorCode = isAppErrorPayload(err) ? err.code : null;
		this.errorMessage = formatAppError(err);
		this.errorAccountId = accountId;
	}

	private invalidateList(): void {
		this.listRequestId += 1;
		this.loading = false;
	}

	dismissError(): void {
		this.errorMessage = null;
		this.errorCode = null;
		this.errorAccountId = null;
	}

	selectAccount(id: string | null): void {
		if (id === null || this.accounts.some((account) => account.id === id)) {
			this.activeAccountId = id;
		}
	}

	async loadAccounts(): Promise<void> {
		if (!isTauri()) return;
		const requestId = ++this.listRequestId;
		this.loading = true;
		try {
			const fetched = await listAccounts();
			if (requestId !== this.listRequestId) return;
			this.accounts = fetched;
			if (!fetched.some((account) => account.id === this.activeAccountId)) {
				this.activeAccountId = fetched[0]?.id ?? null;
			}
		} catch (err: unknown) {
			if (requestId === this.listRequestId && !this.errorMessage) this.setError(err, null);
		} finally {
			if (requestId === this.listRequestId) this.loading = false;
		}
	}

	async addAccount(
		label: string,
		accountType: AccountType,
		portalSubdomain?: string,
		accountId?: string
	): Promise<AccountDto | null> {
		if (!isTauri() || this.busy) return null;
		this.signingIn = true;
		this.dismissError();
		try {
			const account = await openLoginWebview({ label, accountType, portalSubdomain, accountId });
			this.invalidateList();
			const accounts = this.accounts.filter((existing) => existing.id !== account.id);
			accounts.push(account);
			accounts.sort((a, b) => a.label.localeCompare(b.label, undefined, { sensitivity: 'base' }) || a.id.localeCompare(b.id));
			this.accounts = accounts;
			this.activeAccountId = account.id;
			this.library.activateAccount(account.id);
			return account;
		} catch (err: unknown) {
			this.setError(err, accountId ?? null);
			return null;
		} finally {
			this.signingIn = false;
		}
	}

	async deleteAccount(id: string): Promise<boolean> {
		if (!isTauri() || this.busy) return false;
		this.removing = true;
		this.dismissError();
		try {
			await removeAccount(id);
			this.invalidateList();
			this.accounts = this.accounts.filter((account) => account.id !== id);
			if (this.activeAccountId === id) this.activeAccountId = this.accounts[0]?.id ?? null;
			if (this.syncProgress?.account_id === id) this.syncProgress = null;
			return true;
		} catch (err: unknown) {
			this.setError(err, id);
			void this.loadAccounts();
			return false;
		} finally {
			this.removing = false;
		}
	}

	async syncAccount(id: string): Promise<SyncProgress | null> {
		if (!isTauri() || this.busy) return null;
		const runId = ++this.syncRunId;
		this.dismissError();
		this.syncingAccountId = id;
		this.syncProgress = null;
		let accepting = true;
		try {
			const result = await syncAccountLibrary(id, (progress) => {
				if (accepting && this.syncRunId === runId && this.syncingAccountId === id && progress.account_id === id && progress.stage !== 'completed') {
					this.syncProgress = progress;
					if (
						progress.stage === 'courses_ready' &&
						this.activeAccountId === id &&
						this.library.filter.account_id === id
					) {
						void this.library.loadCourses();
					}
				}
			});
			this.syncProgress = result;
			return result;
		} catch (err: unknown) {
			this.syncProgress = null;
			this.setError(err, id);
			return null;
		} finally {
			accepting = false;
			this.syncingAccountId = null;
			void this.loadAccounts();
			if (this.activeAccountId === id) await this.library.refreshAfterSync(id);
		}
	}

	syncActiveAccount(): Promise<SyncProgress | null> {
		return this.activeAccountId ? this.syncAccount(this.activeAccountId) : Promise.resolve(null);
	}
}

export const accountsStore = new AccountsStore();
