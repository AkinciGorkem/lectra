<script lang="ts">
	import type { Snippet } from 'svelte';
	import { isTauri } from '@tauri-apps/api/core';
	import { resizeChildPlayer } from '../../ipc';
	import type { LogicalRect } from '../../types';

	interface StageAnchorProps {
		class?: string;
		children?: Snippet;
	}

	const RECT_EPSILON = 0.5;

	let { class: className = '', children }: StageAnchorProps = $props();
	let anchorEl = $state<HTMLDivElement | null>(null);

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

	$effect(() => {
		if (!isTauri() || !anchorEl) {
			return;
		}
		const element: HTMLDivElement = anchorEl;

		let rafId: number | null = null;
		let lastSent: LogicalRect | null = null;

		function flushBounds() {
			rafId = null;
			const next = measureRect(element);
			if (rectsEqual(lastSent, next)) {
				return;
			}
			lastSent = next;
			void resizeChildPlayer(next).catch(() => undefined);
		}

		function scheduleSync() {
			if (rafId !== null) {
				return;
			}
			rafId = requestAnimationFrame(flushBounds);
		}

		const resizeObserver = new ResizeObserver(scheduleSync);
		resizeObserver.observe(element);
		window.addEventListener('resize', scheduleSync, { passive: true });
		window.addEventListener('scroll', scheduleSync, { capture: true, passive: true });

		scheduleSync();

		return () => {
			if (rafId !== null) {
				cancelAnimationFrame(rafId);
			}
			resizeObserver.disconnect();
			window.removeEventListener('resize', scheduleSync);
			window.removeEventListener('scroll', scheduleSync, { capture: true });
		};
	});
</script>

<div id="player-stage-anchor" bind:this={anchorEl} class={className}>
	{@render children?.()}
</div>
