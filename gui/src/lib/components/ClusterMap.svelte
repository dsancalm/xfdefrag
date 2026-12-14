<script lang="ts">
	import { drawMap, parseCells } from '$lib/map';
	import { theme } from '$lib/theme.svelte';

	let {
		cells,
		cols = 64,
		target = null,
		dim = false,
		label,
		class: cls = ''
	}: {
		cells: string | Uint8Array;
		cols?: number;
		target?: [number, number] | null;
		dim?: boolean;
		label: string;
		class?: string;
	} = $props();

	let canvas: HTMLCanvasElement;
	let width = $state(0);

	const data = $derived(typeof cells === 'string' ? parseCells(cells) : cells);

	$effect(() => {
		// redraw on new cells, size or theme
		void width;
		void theme.dark;
		drawMap(canvas, data, { cols, target });
	});

	$effect(() => {
		const ro = new ResizeObserver(() => (width = canvas.clientWidth));
		ro.observe(canvas);
		return () => ro.disconnect();
	});
</script>

<div role="img" aria-label={label}>
	<canvas bind:this={canvas} class="block w-full {cls}" class:opacity-45={dim} aria-hidden="true"></canvas>
</div>
