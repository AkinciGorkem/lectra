import { isTauri } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
	ACCOUNT_AUTHENTICATED_EVENT,
	listAccounts,
	openLoginWebview,
	removeAccount,
	syncAccountLibrary
} from '../ipc';
import {
	SESSION_OR_CLOUDFLARE_CHALLENGE_CODE,
	formatAppError,
	isAppErrorPayload,
	type AccountDto,
	type AccountType,
	type SyncProgress
} from '../types';

function sortAccounts(accounts: AccountDto[]): AccountDto[] {
	return [...accounts].sort((a, b) => {
		const byLabel = a.label.localeCompare(b.label, undefined, { sensitivity: 'base' });
		return byLabel !== 0 ? byLabel : a.id.localeCompare(b.id);
	});
}

export class AccountsStore {
	accounts = $state<AccountDto[]>([]);
	activeAccountId = $state<string | null>(null);
	activeAccount = $derived<AccountDto | null>(
		this.accounts.find((account) => account.id === this.activeAccountId) ?? null
	);
	loading = $state(false);
	syncing = $state(false);
	syncProgress = $state<SyncProgress | null>(null);
	errorMessage = $state<string | null>(null);
	errorCode = $state<string | null>(null);
	isSessionChallengeError = $derived(this.errorCode === SESSION_OR_CLOUDFLARE_CHALLENGE_CODE);

	private unlistenAuth: UnlistenFn | null = null;
	private authListenerPending = false;

	constructor() {
		this.ensureAuthListener();
	}

	private setError(err: unknown): void {
		this.errorCode = isAppErrorPayload(err) ? err.code : null;
		this.errorMessage = formatAppError(err);
	}

	private upsertLocalAccount(account: AccountDto): void {
		const remaining = this.accounts.filter((existing) => existing.id !== account.id);
		this.accounts = sortAccounts([...remaining, account]);
	}

	ensureAuthListener(): void {
		if (!isTauri() || this.unlistenAuth !== null || this.authListenerPending) {
			return;
		}

		this.authListenerPending = true;
		void listen<AccountDto>(ACCOUNT_AUTHENTICATED_EVENT, (event) => {
			const authenticated = event.payload;
			this.upsertLocalAccount(authenticated);
			this.activeAccountId = authenticated.id;
			this.dismissError();
			void this.loadAccounts(authenticated.id);
		})
			.then((unlisten) => {
				this.unlistenAuth = unlisten;
			})
			.catch((err: unknown) => {
				this.setError(err);
			})
			.finally(() => {
				this.authListenerPending = false;
			});
	}

	disposeAuthListener(): void {
		this.unlistenAuth?.();
		this.unlistenAuth = null;
	}

	dismissError(): void {
		this.errorMessage = null;
		this.errorCode = null;
	}

	selectAccount(id: string | null): void {
		if (id === null || this.accounts.some((account) => account.id === id)) {
			this.activeAccountId = id;
		}
	}

	async loadAccounts(preferredAccountId?: string): Promise<void> {
		if (!isTauri()) {
			return;
		}

		this.ensureAuthListener();
		this.loading = true;

		try {
			const fetched = await listAccounts();
			this.accounts = fetched;

			const targetId = preferredAccountId ?? this.activeAccountId;
			if (targetId && fetched.some((account) => account.id === targetId)) {
				this.activeAccountId = targetId;
			} else {
				this.activeAccountId = fetched[0]?.id ?? null;
			}
		} catch (err: unknown) {
			this.setError(err);
		} finally {
			this.loading = false;
		}
	}

	async addAccount(
		label: string,
		accountType: AccountType,
		portalSubdomain?: string
	): Promise<AccountDto | null> {
		if (!isTauri()) {
			return null;
		}

		this.ensureAuthListener();
		this.dismissError();

		try {
			const created = await openLoginWebview({ label, accountType, portalSubdomain });
			this.upsertLocalAccount(created);
			this.activeAccountId = created.id;
			return created;
		} catch (err: unknown) {
			this.setError(err);
			return null;
		}
	}

	async deleteAccount(id: string): Promise<boolean> {
		if (!isTauri()) {
			return false;
		}

		this.dismissError();

		try {
			await removeAccount(id);
			this.accounts = this.accounts.filter((account) => account.id !== id);
			if (this.activeAccountId === id) {
				this.activeAccountId = this.accounts[0]?.id ?? null;
			}
			if (this.syncProgress?.account_id === id) {
				this.syncProgress = null;
			}
			return true;
		} catch (err: unknown) {
			this.setError(err);
			return false;
		}
	}

	async syncAccount(id: string): Promise<SyncProgress | null> {
		if (!isTauri() || this.syncing) {
			return null;
		}

		this.dismissError();
		this.syncing = true;
		this.syncProgress = null;

		try {
			const result = await syncAccountLibrary(id, (progress) => {
				this.syncProgress = progress;
			});
			this.syncProgress = result;
			await this.loadAccounts(id);
			return result;
		} catch (err: unknown) {
			this.setError(err);
			return null;
		} finally {
			this.syncing = false;
		}
	}

	syncActiveAccount(): Promise<SyncProgress | null> {
		if (!this.activeAccountId) {
			return Promise.resolve(null);
		}
		return this.syncAccount(this.activeAccountId);
	}
}

export const accountsStore = new AccountsStore();
