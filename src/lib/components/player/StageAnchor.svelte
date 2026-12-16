<script lang="ts">
	import type { Snippet } from 'svelte';
	import { isTauri } from '@tauri-apps/api/core';
	import { resizeChildPlayer } from '../../ipc';
	import { overlayStore } from '../../state/overlay.svelte';
	import type { LogicalRect } from '../../types';

	interface StageAnchorProps {
		class?: string;
		children?: Snippet;
	}

	const RECT_EPSILON = 0.5;

	let { class: className = '', children }: StageAnchorProps = $props();
	let anchorEl = $state<HTMLDivElement | null>(null);
	let lastSent: LogicalRect | null = null;
	let rafId: number | null = null;
	let forceNextSync = false;
	let prevOverlayActive = false;

	function measureRect(element: HTMLElement): LogicalRect {
		const bounds = element.getBoundingClientRect();
		return {
			x: bounds.left,
			y: bounds.top,
			width: Math.max(0, bounds.width),
			height: Math.max(0, bounds.height)
		};
	}

	function rectsEqual(a: LogicalRect | null, b: LogicalRect): boolean {
		return (
			a !== null &&
			Math.abs(a.x - b.x) < RECT_EPSILON &&
			Math.abs(a.y - b.y) < RECT_EPSILON &&
			Math.abs(a.width - b.width) < RECT_EPSILON &&
			Math.abs(a.height - b.height) < RECT_EPSILON
		);
	}

	function scheduleSync(force = false): void {
		if (!isTauri() || !anchorEl) {
			return;
		}
		if (force) {
			forceNextSync = true;
		}
		if (rafId !== null) {
			return;
		}
		rafId = requestAnimationFrame(() => {
			rafId = null;
			if (!anchorEl) {
				return;
			}
			const forceFlush = forceNextSync;
			forceNextSync = false;
			const next = measureRect(anchorEl);
			if (!forceFlush && rectsEqual(lastSent, next)) {
				return;
			}
			lastSent = next;
			void resizeChildPlayer(next).catch(() => undefined);
		});
	}

	$effect(() => {
		if (!isTauri() || !anchorEl) {
			return;
		}
		const element: HTMLDivElement = anchorEl;
		lastSent = null;

		const onViewportChange = () => scheduleSync(false);
		const unsubscribeBoundsResync = overlayStore.onBoundsResync(() => scheduleSync(true));

		const resizeObserver = new ResizeObserver(onViewportChange);
		resizeObserver.observe(element);
		window.addEventListener('resize', onViewportChange, { passive: true });
		window.addEventListener('scroll', onViewportChange, { capture: true, passive: true });

		scheduleSync(true);

		return () => {
			if (rafId !== null) {
				cancelAnimationFrame(rafId);
				rafId = null;
			}
			forceNextSync = false;
			unsubscribeBoundsResync();
			resizeObserver.disconnect();
			window.removeEventListener('resize', onViewportChange);
			window.removeEventListener('scroll', onViewportChange, { capture: true });
		};
	});

	$effect(() => {
		const active = overlayStore.hasActiveOverlay;
		if (prevOverlayActive && !active) {
			scheduleSync(true);
		}
		prevOverlayActive = active;
	});
</script>

<div id="player-stage-anchor" bind:this={anchorEl} tabindex="-1" class="focus:outline-none {className}">
	{@render children?.()}
</div>
