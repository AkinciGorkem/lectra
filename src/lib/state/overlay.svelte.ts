import { isTauri } from '@tauri-apps/api/core';
import { SvelteSet } from 'svelte/reactivity';
import { setChildPlayerVisibility } from '../ipc';

// Win32 child WebView2 HWNDs occupy native airspace above all DOM z-index layers,
// so any open modal/drawer/palette must hide the child HWND until every overlay closes.
export class OverlayStore {
	private activeIds = new SvelteSet<string>();
	private visibilitySeq = 0;
	private visibilityChain: Promise<void> = Promise.resolve();
	private boundsResyncListeners = new Set<() => void>();
	private boundsResyncRafId: number | null = null;

	hasActiveOverlay = $derived(this.activeIds.size > 0);

	onBoundsResync(listener: () => void): () => void {
		this.boundsResyncListeners.add(listener);
		return () => {
			this.boundsResyncListeners.delete(listener);
		};
	}

	private scheduleBoundsResync(): void {
		if (typeof requestAnimationFrame !== 'function') {
			return;
		}
		if (this.boundsResyncRafId !== null) {
			cancelAnimationFrame(this.boundsResyncRafId);
		}
		this.boundsResyncRafId = requestAnimationFrame(() => {
			this.boundsResyncRafId = null;
			if (this.activeIds.size > 0) {
				return;
			}
			for (const listener of this.boundsResyncListeners) {
				listener();
			}
		});
	}

	private cancelBoundsResync(): void {
		if (this.boundsResyncRafId !== null && typeof cancelAnimationFrame === 'function') {
			cancelAnimationFrame(this.boundsResyncRafId);
			this.boundsResyncRafId = null;
		}
	}

	private syncVisibility(): void {
		const seq = ++this.visibilitySeq;
		const visible = this.activeIds.size === 0;

		if (visible) {
			this.scheduleBoundsResync();
		} else {
			this.cancelBoundsResync();
		}

		if (!isTauri()) {
			return;
		}

		this.visibilityChain = this.visibilityChain.then(async () => {
			if (seq !== this.visibilitySeq) {
				return;
			}
			try {
				await setChildPlayerVisibility(visible);
			} catch {
				return;
			}
			if (visible && seq === this.visibilitySeq) {
				this.scheduleBoundsResync();
			}
		});
	}

	openOverlay(id: string): void {
		if (!id || this.activeIds.has(id)) {
			return;
		}
		const wasEmpty = this.activeIds.size === 0;
		this.activeIds.add(id);
		if (wasEmpty) {
			this.syncVisibility();
		}
	}

	closeOverlay(id: string): void {
		if (!this.activeIds.delete(id)) {
			return;
		}
		if (this.activeIds.size === 0) {
			this.syncVisibility();
		}
	}
}

export const overlayStore = new OverlayStore();
