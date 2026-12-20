<script lang="ts">
	import { onDestroy } from 'svelte';
	import {
		Building2,
		Check,
		Globe,
		GraduationCap,
		LogIn,
		Plus,
		RefreshCw,
		ShieldAlert,
		Sparkles,
		Trash2,
		TriangleAlert,
		User,
		X
	} from 'lucide-svelte';
	import { accountsStore as defaultAccounts, type AccountsStore } from '../../state/accounts.svelte';
	import { libraryStore as defaultLibrary, type LibraryStore } from '../../state/library.svelte';
	import type { AccountDto, AccountType } from '../../types';
	import { focusTrap } from '../common/focusTrap';

	interface AccountSwitcherProps {
		accountsStore?: AccountsStore;
		libraryStore?: LibraryStore;
		onOverlayChange?: (open: boolean) => void;
	}

	interface AccountTypeOption {
		value: AccountType;
		label: string;
		description: string;
		hostHint: string;
	}

	const ACCOUNT_TYPE_OPTIONS: readonly AccountTypeOption[] = [
		{
			value: 'personal',
			label: 'Personal',
			description: 'Standard purchased courses',
			hostHint: 'www.udemy.com'
		},
		{
			value: 'personal_plan',
			label: 'Personal Plan',
			description: 'Consumer subscription + library',
			hostHint: 'www.udemy.com'
		},
		{
			value: 'business',
			label: 'Business SSO',
			description: 'Organization tenant portal',
			hostHint: '<tenant>.udemy.com'
		},
		{
			value: 'gale',
			label: 'Gale Library',
			description: 'Public library portal access',
			hostHint: 'gale.udemy.com'
		}
	];

	const ACCOUNT_TYPE_BADGE: Record<AccountType, string> = {
		personal: 'Personal',
		personal_plan: 'Plan',
		business: 'Business',
		gale: 'Gale'
	};

	const ACCOUNT_TYPE_ICON: Record<AccountType, typeof User> = {
		personal: User,
		personal_plan: Sparkles,
		business: Building2,
		gale: GraduationCap
	};

	const SYNC_STAGE_LABELS: Record<string, string> = {
		fetching_courses: 'Fetching courses',
		courses_ready: 'Courses loaded',
		syncing_curriculum: 'Syncing curriculum',
		completed: 'Sync complete'
	};

	let {
		accountsStore = defaultAccounts,
		libraryStore = defaultLibrary,
		onOverlayChange
	}: AccountSwitcherProps = $props();

	let modalOpen = $state(false);
	let submitting = $state(false);
	let confirmingRemoveId = $state<string | null>(null);
	let progressDismissed = $state(false);

	let formLabel = $state('');
	let formAccountType = $state<AccountType>('personal');
	let formPortalSubdomain = $state('');
	let formError = $state<string | null>(null);
	let reconnectId = $state<string | null>(null);

	const activeAccount = $derived(accountsStore.activeAccount);
	const errorAccount = $derived(accountsStore.accounts.find((account) => account.id === accountsStore.errorAccountId));
	const progressAccount = $derived(accountsStore.accounts.find((account) => account.id === visibleProgress?.account_id));

	const visibleProgress = $derived.by(() => {
		const progress = accountsStore.syncProgress;
		if (!progress) {
			return null;
		}
		if (accountsStore.syncing) {
			return progress;
		}
		if (progressDismissed) {
			return null;
		}
		if (activeAccount && progress.account_id === activeAccount.id) {
			return progress;
		}
		return null;
	});

	const syncPercent = $derived.by<number | null>(() => {
		if (!visibleProgress) {
			return null;
		}
		if (visibleProgress.total_courses > 0) {
			return Math.min(
				100,
				Math.round((visibleProgress.courses_synced / visibleProgress.total_courses) * 100)
			);
		}
		if (visibleProgress.stage === 'completed') {
			return 100;
		}
		return null;
	});

	const syncStageLabel = $derived(
		visibleProgress ? (SYNC_STAGE_LABELS[visibleProgress.stage] ?? visibleProgress.stage) : ''
	);

	function setModalOpen(open: boolean) {
		if (modalOpen === open) {
			return;
		}
		modalOpen = open;
		onOverlayChange?.(open);
	}

	onDestroy(() => {
		if (modalOpen) {
			onOverlayChange?.(false);
		}
	});

	function openAddModal(prefill?: AccountDto | null) {
		if (accountsStore.busy) return;
		reconnectId = prefill?.id ?? null;
		formError = null;
		confirmingRemoveId = null;
		if (prefill) {
			formLabel = prefill.label;
			formAccountType = prefill.account_type;
			formPortalSubdomain = prefill.account_type === 'business' ? prefill.portal_subdomain : '';
		} else {
			formLabel = '';
			formAccountType = 'personal';
			formPortalSubdomain = '';
		}
		setModalOpen(true);
	}

	function closeModal() {
		if (submitting) {
			return;
		}
		formError = null;
		setModalOpen(false);
	}

	async function handleAddAccountSubmit(event: SubmitEvent) {
		event.preventDefault();
		if (submitting || accountsStore.busy) return;
		formError = null;

		const label = formLabel.trim();
		if (!label) {
			formError = 'Enter a display label for this account.';
			return;
		}
		const accountId = reconnectId ?? undefined;
		const portal = formAccountType === 'business' ? formPortalSubdomain.trim() : undefined;
		submitting = true;
		const account = await accountsStore.addAccount(label, formAccountType, portal, accountId);
		submitting = false;
		if (account) {
			if (!accountId) libraryStore.setView('library');
			setModalOpen(false);
			progressDismissed = false;
			void accountsStore.syncAccount(account.id);
		} else {
			formError = accountsStore.errorMessage ?? 'Account sign-in requires the Lectra desktop runtime.';
			accountsStore.dismissError();
		}
	}

	function handleSelectAccount(accountId: string) {
		confirmingRemoveId = null;
		accountsStore.selectAccount(accountId);
	}

	async function handleSyncNow() {
		if (!activeAccount || accountsStore.busy) {
			return;
		}
		confirmingRemoveId = null;
		progressDismissed = false;
		await accountsStore.syncAccount(activeAccount.id);
	}

	async function handleConfirmRemove(accountId: string) {
		confirmingRemoveId = null;
		await accountsStore.deleteAccount(accountId);
	}

	function formatLastSync(timestampSec: number | null): string {
		if (timestampSec === null) {
			return 'Never synced';
		}
		const date = new Date(timestampSec * 1000);
		return `Synced ${date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}`;
	}
</script>

<section
	aria-label="Udemy accounts and library sync"
	class="fluent-bar shrink-0 select-none"
>
	<div class="flex flex-wrap items-center justify-between gap-2 px-3 py-1.5">
		<div class="flex min-w-0 flex-1 items-center gap-1.5 overflow-x-auto">
			{#if accountsStore.loading && accountsStore.accounts.length === 0}
				<span class="px-2 py-1 text-xs text-[var(--text-secondary)]">Loading accounts...</span>
			{:else if accountsStore.accounts.length === 0}
				<div class="flex items-center gap-2 px-1 py-0.5 text-xs text-[var(--text-secondary)]">
					<Globe class="h-3.5 w-3.5 text-[var(--text-muted)]" />
					<span>No Udemy accounts connected</span>
				</div>
			{:else}
				<div role="tablist" aria-label="Connected accounts" class="flex items-center gap-1">
					{#each accountsStore.accounts as account (account.id)}
						{@const isSelected = account.id === accountsStore.activeAccountId}
						{@const AccountIcon = ACCOUNT_TYPE_ICON[account.account_type]}
						<button
							type="button"
							role="tab"
							aria-selected={isSelected}
							onclick={() => handleSelectAccount(account.id)}
							class="group relative flex h-7 max-w-[220px] items-center gap-1.5 rounded-[6px] border px-2.5 text-xs transition-colors {isSelected
								? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)] text-[var(--text-primary)]'
								: 'border-transparent bg-transparent text-[var(--text-secondary)] hover:border-[var(--border-subtle)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
						>
							<AccountIcon
								class="h-3.5 w-3.5 shrink-0 {isSelected
									? 'text-[var(--accent-primary)]'
									: 'text-[var(--text-muted)]'}"
							/>

							<span class="truncate font-medium">{account.label}</span>
							<span
								class="shrink-0 rounded bg-white/[0.06] px-1.5 py-0.5 text-[10px] leading-none text-[var(--text-secondary)]"
							>
								{account.account_type === 'business'
									? account.portal_subdomain
									: ACCOUNT_TYPE_BADGE[account.account_type]}
							</span>
						</button>
					{/each}
				</div>
			{/if}
		</div>

		<div class="flex shrink-0 items-center gap-1.5">
			{#if activeAccount}
				<span class="hidden text-[11px] text-[var(--text-muted)] sm:inline">
					{activeAccount.portal_subdomain}.udemy.com · {formatLastSync(activeAccount.last_sync_at)}
				</span>

				<button
					type="button"
					disabled={accountsStore.busy}
					onclick={() => void handleSyncNow()}
					class="inline-flex h-7 items-center gap-1.5 rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-elevated-alt)] px-2.5 text-xs font-medium text-[var(--text-primary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] disabled:cursor-not-allowed disabled:opacity-55"
				>
					<RefreshCw
						class="h-3.5 w-3.5 text-[var(--accent-primary)] {accountsStore.syncing
							? 'animate-spin'
							: ''}"
					/>
					<span>{accountsStore.syncing ? 'Syncing...' : 'Sync Now'}</span>
				</button>

				{#if confirmingRemoveId === activeAccount.id}
					<div class="flex items-center gap-1 rounded-[6px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-2 py-0.5 text-[11px]">
						<span class="text-[var(--status-danger)]">Remove?</span>
						<button
							type="button"
							disabled={accountsStore.busy}
							onclick={() => void handleConfirmRemove(activeAccount.id)}
							class="rounded px-1.5 py-0.5 font-medium text-[var(--text-primary)] hover:bg-white/10 disabled:opacity-50"
						>
							Confirm
						</button>
						<button
							type="button"
							onclick={() => {
								confirmingRemoveId = null;
							}}
							class="rounded px-1 py-0.5 text-[var(--text-secondary)] hover:bg-white/10"
						>
							Cancel
						</button>
					</div>
				{:else}
					<button
						type="button"
						disabled={accountsStore.busy}
						onclick={() => {
							confirmingRemoveId = activeAccount.id;
						}}
						aria-label="Remove active account"
						title="Remove account"
						class="inline-flex h-7 w-7 items-center justify-center rounded-[6px] border border-transparent text-[var(--text-secondary)] transition-colors hover:border-[var(--status-danger-border)] hover:bg-[var(--status-danger-bg)] hover:text-[var(--status-danger)] disabled:cursor-not-allowed disabled:opacity-45"
					>
						<Trash2 class="h-3.5 w-3.5" />
					</button>
				{/if}
			{/if}

			<button
				type="button"
				disabled={accountsStore.busy}
				onclick={() => openAddModal()}
				class="fluent-btn-accent inline-flex h-7 items-center gap-1.5 rounded-[6px] px-2.5 text-xs font-semibold transition-colors"
			>
				<Plus class="h-3.5 w-3.5" />
				<span>Add Account</span>
			</button>
		</div>
	</div>

	{#if visibleProgress}
		<div
			role="status"
			aria-live="polite"
			class="border-t border-[var(--border-subtle)] bg-[var(--surface-base)]/80 px-3 py-2"
		>
			<div class="flex items-center justify-between gap-3 text-xs">
				<div class="flex min-w-0 items-center gap-2">
					{#if visibleProgress.stage === 'completed' && !accountsStore.syncing}
						<Check class="h-3.5 w-3.5 shrink-0 text-[var(--status-success)]" />
					{:else}
						<RefreshCw class="h-3.5 w-3.5 shrink-0 animate-spin text-[var(--accent-primary)]" />
					{/if}
					<span class="shrink-0 font-medium text-[var(--text-primary)]">{syncStageLabel}</span>
					{#if progressAccount && progressAccount.id !== activeAccount?.id}
						<span class="truncate text-[var(--text-secondary)]">{progressAccount.label}</span>
					{/if}
					<span class="truncate text-[var(--text-secondary)]">
						{visibleProgress.current_course_title ?? visibleProgress.message}
					</span>
				</div>

				<div class="flex shrink-0 items-center gap-2 text-[11px] text-[var(--text-secondary)]">
					<span>
						{#if visibleProgress.total_courses > 0}
							{visibleProgress.courses_synced}/{visibleProgress.total_courses} courses · {visibleProgress.lectures_synced} lectures
						{:else}
							{visibleProgress.lectures_synced} lectures
						{/if}
					</span>
					{#if !accountsStore.syncing}
						<button
							type="button"
							onclick={() => {
								progressDismissed = true;
							}}
							aria-label="Dismiss sync status"
							class="rounded p-0.5 text-[var(--text-muted)] hover:bg-white/10 hover:text-[var(--text-primary)]"
						>
							<X class="h-3 w-3" />
						</button>
					{/if}
				</div>
			</div>

			<div class="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-white/[0.08]">
				{#if syncPercent === null}
					<div class="h-full w-1/3 animate-pulse rounded-full bg-[var(--accent-primary)]"></div>
				{:else}
					<div
						class="h-full rounded-full transition-all duration-200 {visibleProgress.stage === 'completed'
							? 'bg-[var(--status-success)]'
							: 'bg-[var(--accent-primary)]'}"
						style="width: {syncPercent}%"
					></div>
				{/if}
			</div>
		</div>
	{/if}

	{#if accountsStore.errorMessage}
		<div
			role="alert"
			class="flex items-start justify-between gap-3 border-t px-3 py-2 text-xs {accountsStore.isSessionChallengeError
				? 'border-[var(--status-warning-border)] bg-[var(--status-warning-bg)]'
				: 'border-[var(--status-danger-border)] bg-[var(--status-danger-bg)]'}"
		>
			<div class="flex min-w-0 items-start gap-2">
				{#if accountsStore.isSessionChallengeError}
					<ShieldAlert class="mt-0.5 h-4 w-4 shrink-0 text-[var(--status-warning)]" />
				{:else}
					<TriangleAlert class="mt-0.5 h-4 w-4 shrink-0 text-[var(--status-danger)]" />
				{/if}
				<div class="min-w-0 space-y-0.5">
					{#if accountsStore.isSessionChallengeError}
						<p class="font-semibold text-[var(--status-warning)]">
							Udemy session expired or Cloudflare check required
						</p>
					{/if}
					<p class="break-words text-[var(--text-primary)]">
						{errorAccount && errorAccount.id !== activeAccount?.id ? `${errorAccount.label}: ` : ''}{accountsStore.errorMessage}
					</p>
					{#if accountsStore.isSessionChallengeError && errorAccount}
						<p class="text-[var(--text-secondary)]">Complete the check in the sign-in window, then Lectra will retry sync.</p>
					{/if}
				</div>
			</div>

			<div class="flex shrink-0 items-center gap-1.5">
				{#if accountsStore.isSessionChallengeError && errorAccount}
					<button
						type="button"
						disabled={accountsStore.busy}
						onclick={() => openAddModal(errorAccount)}
						class="inline-flex h-6 items-center gap-1 rounded-[5px] border border-[var(--status-warning-border)] bg-black/25 px-2 text-[11px] font-medium text-[var(--status-warning)] transition-colors hover:bg-black/40"
					>
						<LogIn class="h-3 w-3" />
						<span>Sign in again</span>
					</button>
				{:else if accountsStore.errorCode === 'SYNC' && errorAccount}
					<button
						type="button"
						disabled={accountsStore.busy}
						onclick={() => {
							if (errorAccount) {
								progressDismissed = false;
								void accountsStore.syncAccount(errorAccount.id);
							}
						}}
						class="rounded px-2 py-1 font-medium text-[var(--text-primary)] hover:bg-white/10 disabled:opacity-50"
					>
						Retry sync
					</button>
				{/if}
				<button
					type="button"
					onclick={() => accountsStore.dismissError()}
					aria-label="Dismiss error"
					class="rounded p-1 text-[var(--text-secondary)] hover:bg-white/10 hover:text-[var(--text-primary)]"
				>
					<X class="h-3.5 w-3.5" />
				</button>
			</div>
		</div>
	{/if}
</section>

{#if modalOpen}
	<div
		class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-[2px]"
		role="presentation"
		onclick={(event) => {
			if (event.target === event.currentTarget) {
				closeModal();
			}
		}}
	>
		<div
			use:focusTrap={{ onEscape: closeModal }}
			role="dialog"
			aria-modal="true"
			aria-labelledby="add-account-dialog-title"
			class="fluent-flyout w-full max-w-md p-5 text-[var(--text-primary)]"
		>
			<div class="flex items-start justify-between gap-3">
				<div>
					<h2 id="add-account-dialog-title" class="text-sm font-semibold text-[var(--text-primary)]">
						{reconnectId ? 'Sign in to the same account' : 'Connect Udemy Account'}
					</h2>
					<p class="mt-0.5 text-xs text-[var(--text-secondary)]">
						Sign in through an isolated WebView2 window. Session cookies are stored in Windows
						Credential Manager.
					</p>
				</div>
				<button
					type="button"
					onclick={closeModal}
					disabled={submitting}
					aria-label="Close modal"
					class="rounded-[6px] p-1 text-[var(--text-secondary)] transition-colors hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
				>
					<X class="h-4 w-4" />
				</button>
			</div>

			<form onsubmit={(event) => void handleAddAccountSubmit(event)} class="mt-4 space-y-4">
				<div class="space-y-1.5">
					<label for="account-label-input" class="block text-xs font-medium text-[var(--text-primary)]">
						Account label
					</label>
					<input
						id="account-label-input"
						type="text"
						bind:value={formLabel}
						disabled={submitting || reconnectId !== null}
						placeholder="e.g. Personal, Work SSO, Local Library"
						autocomplete="off"
						class="h-8 w-full rounded-[6px] border border-[var(--border-strong)] bg-[var(--surface-base)] px-2.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
					/>
				</div>

				<fieldset class="space-y-1.5" disabled={submitting || reconnectId !== null}>
					<legend class="text-xs font-medium text-[var(--text-primary)]">Account type</legend>
					<div class="grid grid-cols-2 gap-2">
						{#each ACCOUNT_TYPE_OPTIONS as option (option.value)}
							{@const selected = formAccountType === option.value}
							<button
								type="button"
								aria-pressed={selected}
								onclick={() => {
									formAccountType = option.value;
									formError = null;
								}}
								class="flex flex-col items-start rounded-[7px] border p-2.5 text-left transition-colors {selected
									? 'border-[var(--accent-primary)] bg-[var(--accent-subtle)]'
									: 'border-[var(--border-subtle)] bg-[var(--surface-base)] hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)]'}"
							>
								<span class="text-xs font-semibold text-[var(--text-primary)]">{option.label}</span>
								<span class="mt-0.5 text-[11px] leading-snug text-[var(--text-secondary)]">
									{option.description}
								</span>
								<span class="mt-1 font-mono text-[10px] text-[var(--text-muted)]">
									{option.hostHint}
								</span>
							</button>
						{/each}
					</div>
				</fieldset>

				{#if formAccountType === 'business'}
					<div class="space-y-1.5">
						<label
							for="business-subdomain-input"
							class="block text-xs font-medium text-[var(--text-primary)]"
						>
							Organization portal
						</label>
						<div class="flex h-8 items-center overflow-hidden rounded-[6px] border border-[var(--border-strong)] bg-[var(--surface-base)] focus-within:border-[var(--accent-primary)]">
							<input
								id="business-subdomain-input"
								type="text"
								bind:value={formPortalSubdomain}
								disabled={submitting || reconnectId !== null}
								placeholder="https://acme-corp.udemy.com"
								autocomplete="off"
								class="h-full min-w-0 flex-1 bg-transparent px-2.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:outline-none"
							/>
						</div>
					</div>
				{/if}

				{#if submitting}
					<p role="status" class="text-xs text-[var(--text-secondary)]">
						Waiting for sign-in — close the sign-in window to cancel.
					</p>
				{/if}

				{#if formError}
					<div
						role="alert"
						class="flex items-start gap-2 rounded-[6px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-2.5 py-2 text-xs text-[var(--status-danger)]"
					>
						<TriangleAlert class="mt-0.5 h-3.5 w-3.5 shrink-0" />
						<span>{formError}</span>
					</div>
				{/if}

				<div class="flex items-center justify-end gap-2 pt-1">
					<button
						type="button"
						disabled={submitting}
						onclick={closeModal}
						class="h-8 rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-elevated-alt)] px-3 text-xs font-medium text-[var(--text-primary)] transition-colors hover:bg-[var(--surface-hover)] disabled:opacity-50"
					>
						Cancel
					</button>
					<button
						type="submit"
						disabled={submitting}
						class="fluent-btn-accent inline-flex h-8 items-center gap-1.5 rounded-[6px] px-3 text-xs font-semibold transition-colors disabled:cursor-not-allowed disabled:opacity-55"
					>
						<LogIn class="h-3.5 w-3.5" />
						<span>{submitting ? 'Waiting for sign-in…' : 'Open Sign-In Window'}</span>
					</button>
				</div>
			</form>
		</div>
	</div>
{/if}
