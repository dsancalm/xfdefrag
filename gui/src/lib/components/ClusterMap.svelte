<script lang="ts">
	import { cellAt, drawMap, parseCells } from '$lib/map';
	import { theme } from '$lib/theme.svelte';

	let {
		cells,
		cols = 64,
		target = null,
		marks = null,
		onpick = undefined,
		dim = false,
		label
	}: {
		cells: string | Uint8Array;
		cols?: number;
		target?: [number, number] | null;
		marks?: Uint8Array | null;
		/** a click on a marked cell */
		onpick?: (cell: number) => void;
		dim?: boolean;
		label: string;
	} = $props();

	let canvas: HTMLCanvasElement;
	let width = $state(0);

	const data = $derived(typeof cells === 'string' ? parseCells(cells) : cells);

	$effect(() => {
		// redraw on new cells, size or theme
		void width;
		void theme.dark;
		drawMap(canvas, data, { cols, target, marks });
	});

	const marked = (e: MouseEvent) => !!marks?.[cellAt(e, cols)];

	$effect(() => {
		const ro = new ResizeObserver(() => (width = canvas.clientWidth));
		ro.observe(canvas);
		return () => ro.disconnect();
	});
</script>

<div role="img" aria-label={label}>
	<!-- with the mouse only: the screen that passes onpick has buttons that do the same -->
	<canvas
		bind:this={canvas}
		class="block w-full"
		class:opacity-45={dim}
		aria-hidden="true"
		onclick={(e) => marked(e) && onpick?.(cellAt(e, cols))}
		onmousemove={(e) => (canvas.style.cursor = marked(e) ? 'pointer' : '')}
	></canvas>
</div>
