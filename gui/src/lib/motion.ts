// SPDX-License-Identifier: MIT
import { cubicOut } from 'svelte/easing';
import { prefersReducedMotion } from 'svelte/motion';

/** For `animate:flip`: the rows of a list slide to their new place. */
export const glide = () => ({ duration: prefersReducedMotion.current ? 0 : 280, easing: cubicOut });

/** The veil behind a dialog, and the dialog itself. */
export const veil = 'motion-reduce:animate-none data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0 duration-250 data-[state=closed]:duration-150 fixed inset-0 z-50 bg-black/40 dark:bg-black/60';
export const dialog =
	'motion-reduce:animate-none data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0 duration-250 data-[state=closed]:duration-150 ease-settle data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95 data-[state=open]:slide-in-from-bottom-3 fixed top-1/2 left-1/2 z-50 -translate-x-1/2 -translate-y-1/2 gap-3 rounded-xl bg-popover p-6 text-popover-foreground shadow-panel outline-none';
