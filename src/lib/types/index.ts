export const SESSION_OR_CLOUDFLARE_CHALLENGE_CODE = 'SESSION_OR_CLOUDFLARE_CHALLENGE';

export interface AppErrorPayload {
	code: string;
	message: string;
}

export interface BackdropStatus {
	mica_applied: boolean;
	fallback_hex: string;
}

export type AccountType = 'personal' | 'personal_plan' | 'business' | 'gale';

export interface AccountDto {
	id: string;
	label: string;
	account_type: AccountType;
	portal_subdomain: string;
	keyring_service_key: string;
	last_sync_at: number | null;
}

export interface SyncProgress {
	account_id: string;
	stage: string;
	courses_synced: number;
	total_courses: number;
	lectures_synced: number;
	current_course_title: string | null;
	message: string;
}

export function isAppErrorPayload(value: unknown): value is AppErrorPayload {
	if (typeof value !== 'object' || value === null) {
		return false;
	}
	if (!('code' in value) || !('message' in value)) {
		return false;
	}
	return typeof value.code === 'string' && typeof value.message === 'string';
}

export function formatAppError(err: unknown): string {
	if (isAppErrorPayload(err)) {
		return err.message;
	}
	if (err instanceof Error) {
		return err.message;
	}
	if (typeof err === 'string') {
		return err;
	}
	return 'An unexpected error occurred.';
}
