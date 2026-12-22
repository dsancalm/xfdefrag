<!-- SPDX-License-Identifier: MIT -->
<script lang="ts">
	// A figure that runs to its value. Screen readers get only the value.
	import { cubicOut } from 'svelte/easing';
	import { prefersReducedMotion, Tween } from 'svelte/motion';

	let { value, from, format }: { value: number; from: number; format: (n: number) => string } = $props();

	// svelte-ignore state_referenced_locally (only where it starts)
	const shown = new Tween(from, { easing: cubicOut });
	$effect(() => {
		shown.set(value, { duration: prefersReducedMotion.current ? 0 : 900 });
	});
</script>

<span aria-hidden="true">{format(Math.round(shown.current))}</span><span class="sr-only">{format(value)}</span>
