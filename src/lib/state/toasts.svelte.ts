export type ToastKind = 'info' | 'success' | 'warning' | 'error';

export interface ToastAction {
	label: string;
	onClick: () => void | Promise<void>;
}

export interface ToastItem {
	id: string;
	kind: ToastKind;
	title: string;
	message?: string;
	action?: ToastAction;
	createdAt: number;
}

export interface PushToastOptions {
	kind?: ToastKind;
	title: string;
	message?: string;
	action?: ToastAction;
	durationMs?: number;
}

const MAX_VISIBLE_TOASTS = 5;
const DEFAULT_INFO_DURATION_MS = 5000;
const DEFAULT_ALERT_DURATION_MS = 7000;
const DEFAULT_ACTION_DURATION_MS = 9000;

export class ToastStore {
	items = $state<ToastItem[]>([]);

	private nextSeq = 0;
	private timers = new Map<string, ReturnType<typeof setTimeout>>();

	push(options: PushToastOptions): string {
		const kind: ToastKind = options.kind ?? 'info';
		const id = `toast-${++this.nextSeq}-${Date.now()}`;
		const item: ToastItem = {
			id,
			kind,
			title: options.title,
			message: options.message,
			action: options.action,
			createdAt: Date.now()
		};

		const next = [...this.items, item];
		while (next.length > MAX_VISIBLE_TOASTS) {
			const evicted = next.shift();
			if (evicted) {
				this.clearTimer(evicted.id);
			}
		}
		this.items = next;

		const defaultDuration = options.action
			? DEFAULT_ACTION_DURATION_MS
			: kind === 'error' || kind === 'warning'
				? DEFAULT_ALERT_DURATION_MS
				: DEFAULT_INFO_DURATION_MS;
		const durationMs = options.durationMs ?? defaultDuration;

		if (durationMs > 0) {
			const timer = setTimeout(() => {
				this.dismiss(id);
			}, durationMs);
			this.timers.set(id, timer);
		}

		return id;
	}

	info(title: string, message?: string, action?: ToastAction, durationMs?: number): string {
		return this.push({ kind: 'info', title, message, action, durationMs });
	}

	success(title: string, message?: string, action?: ToastAction, durationMs?: number): string {
		return this.push({ kind: 'success', title, message, action, durationMs });
	}

	warning(title: string, message?: string, action?: ToastAction, durationMs?: number): string {
		return this.push({ kind: 'warning', title, message, action, durationMs });
	}

	error(title: string, message?: string, action?: ToastAction, durationMs?: number): string {
		return this.push({ kind: 'error', title, message, action, durationMs });
	}

	dismiss(id: string): void {
		this.clearTimer(id);
		this.items = this.items.filter((item) => item.id !== id);
	}

	runAction(id: string): void {
		const target = this.items.find((item) => item.id === id);
		if (!target?.action) {
			return;
		}
		const callback = target.action.onClick;
		this.dismiss(id);
		void callback();
	}

	clear(): void {
		for (const timer of this.timers.values()) {
			clearTimeout(timer);
		}
		this.timers.clear();
		this.items = [];
	}

	private clearTimer(id: string): void {
		const timer = this.timers.get(id);
		if (timer !== undefined) {
			clearTimeout(timer);
			this.timers.delete(id);
		}
	}
}

export const toastStore = new ToastStore();
