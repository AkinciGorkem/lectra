import type { ActionReturn } from 'svelte/action';

export interface FocusTrapOptions {
	onEscape?: () => void;
}

const FOCUSABLE_SELECTOR = [
	'button:not([disabled])',
	'[href]',
	'input:not([disabled])',
	'select:not([disabled])',
	'textarea:not([disabled])',
	'[tabindex]:not([tabindex="-1"])'
].join(', ');

function getFocusableElements(container: HTMLElement): HTMLElement[] {
	return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
		(el) =>
			el.getAttribute('aria-hidden') !== 'true' &&
			el.getClientRects().length > 0 &&
			getComputedStyle(el).visibility !== 'hidden'
	);
}

function focusContainer(element: HTMLElement): void {
	if (!element.hasAttribute('tabindex')) {
		element.setAttribute('tabindex', '-1');
	}
	element.focus({ preventScroll: true });
}

function restoreFocus(previouslyFocused: HTMLElement | null, container: HTMLElement): void {
	const currentActive = document.activeElement;
	if (
		currentActive instanceof HTMLElement &&
		!container.contains(currentActive) &&
		currentActive.closest('[role="dialog"]') !== null
	) {
		return;
	}

	if (
		previouslyFocused &&
		previouslyFocused.isConnected &&
		previouslyFocused !== document.body &&
		!container.contains(previouslyFocused)
	) {
		previouslyFocused.focus({ preventScroll: true });
		if (document.activeElement === previouslyFocused) {
			return;
		}
	}

	const stageAnchor = document.getElementById('player-stage-anchor');
	if (stageAnchor instanceof HTMLElement) {
		focusContainer(stageAnchor);
		if (document.activeElement === stageAnchor) {
			return;
		}
	}

	if (document.activeElement instanceof HTMLElement && document.activeElement !== document.body) {
		document.activeElement.blur();
	}
	document.body?.focus({ preventScroll: true });
}

export function focusTrap(
	node: HTMLElement,
	options?: FocusTrapOptions
): ActionReturn<FocusTrapOptions | undefined> {
	let currentOptions = options;
	const previouslyFocused =
		document.activeElement instanceof HTMLElement ? document.activeElement : null;

	if (!node.contains(document.activeElement)) {
		const initialTarget = getFocusableElements(node)[0];
		if (initialTarget) {
			initialTarget.focus({ preventScroll: true });
		} else {
			focusContainer(node);
		}
	}

	function handleKeyDown(event: KeyboardEvent): void {
		if (event.key === 'Escape') {
			if (currentOptions?.onEscape) {
				event.preventDefault();
				event.stopPropagation();
				currentOptions.onEscape();
			}
			return;
		}

		if (event.key !== 'Tab') {
			return;
		}

		const focusable = getFocusableElements(node);
		const first = focusable[0];
		const last = focusable[focusable.length - 1];

		if (!first || !last) {
			event.preventDefault();
			focusContainer(node);
			return;
		}

		const active = document.activeElement;
		if (!node.contains(active)) {
			event.preventDefault();
			(event.shiftKey ? last : first).focus();
			return;
		}

		if (event.shiftKey) {
			if (active === first || active === node) {
				event.preventDefault();
				last.focus();
			}
		} else if (active === last) {
			event.preventDefault();
			first.focus();
		}
	}

	document.addEventListener('keydown', handleKeyDown);

	return {
		update(nextOptions?: FocusTrapOptions) {
			currentOptions = nextOptions;
		},
		destroy() {
			document.removeEventListener('keydown', handleKeyDown);
			// Wait for Svelte's current unmount/mount flush so view switches (e.g. Ctrl+K jump)
			// detach old elements and mount #player-stage-anchor before focus restoration runs.
			queueMicrotask(() => {
				restoreFocus(previouslyFocused, node);
			});
		}
	};
}
