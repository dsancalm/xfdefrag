import { cubicOut } from 'svelte/easing';
import { prefersReducedMotion } from 'svelte/motion';

/** For `animate:flip`: the rows of a list slide to their new place. */
export const glide = () => ({ duration: prefersReducedMotion.current ? 0 : 280, easing: cubicOut });
