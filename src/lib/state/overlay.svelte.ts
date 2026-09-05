import { isTauri } from '@tauri-apps/api/core';
import { SvelteSet } from 'svelte/reactivity';
import { setChildPlayerVisibility } from '../ipc';

// Win32 child WebView2 HWNDs occupy native airspace above all DOM z-index layers,
// so any open modal/drawer/palette must hide the child HWND until every overlay closes.
export class OverlayStore {
	private activeIds = new SvelteSet<string>();
	hasActiveOverlay = $derived(this.activeIds.size > 0);

	openOverlay(id: string): void {
		if (!id || this.activeIds.has(id)) {
			return;
		}
		const wasEmpty = this.activeIds.size === 0;
		this.activeIds.add(id);
		if (wasEmpty && isTauri()) {
			void setChildPlayerVisibility(false).catch(() => undefined);
		}
	}

	closeOverlay(id: string): void {
		if (!this.activeIds.delete(id)) {
			return;
		}
		if (this.activeIds.size === 0 && isTauri()) {
			void setChildPlayerVisibility(true).catch(() => undefined);
		}
	}
}

export const overlayStore = new OverlayStore();
