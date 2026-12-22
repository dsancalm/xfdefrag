<script lang="ts">
	import { untrack } from 'svelte';
	import { prefersReducedMotion } from 'svelte/motion';
	import { cellAt, MapView, parseCells } from '$lib/map';
	import { theme } from '$lib/theme.svelte';

	let {
		cells,
		cols = 64,
		targets = [],
		marks = null,
		onpick = undefined,
		from = undefined,
		scan = false,
		live = false,
		dim = false,
		label
	}: {
		cells: string | Uint8Array;
		cols?: number;
		targets?: [number, number][];
		marks?: Uint8Array | null;
		/** a click on a marked cell */
		onpick?: (cell: number) => void;
		/** the cells it starts from, to show what changed */
		from?: Uint8Array;
		/** the drive is being read: there are no cells yet */
		scan?: boolean;
		/** the drive is being worked on */
		live?: boolean;
		dim?: boolean;
		label: string;
	} = $props();

	let canvas: HTMLCanvasElement;
	let view: MapView;

	const data = $derived(typeof cells === 'string' ? parseCells(cells) : cells);

	$effect(() => {
		view = new MapView(canvas, untrack(() => from));
		const ro = new ResizeObserver(() => view.resize());
		ro.observe(canvas);
		return () => {
			ro.disconnect();
			view.destroy();
		};
	});

	$effect(() => view.set(data, { cols, targets, marks, scan, live, motion: !prefersReducedMotion.current }));

	$effect(() => {
		void theme.dark;
		view.resize();
	});

	const marked = (e: MouseEvent) => !!marks?.[cellAt(e, cols)];
</script>

<div role="img" aria-label={label}>
	<!-- with the mouse only: the screen that passes onpick has buttons that do the same -->
	<canvas
		bind:this={canvas}
		class="block w-full transition-opacity duration-500 {dim ? 'opacity-45' : ''}"
		aria-hidden="true"
		onclick={(e) => marked(e) && onpick?.(cellAt(e, cols))}
		onmousemove={(e) => (canvas.style.cursor = marked(e) ? 'pointer' : '')}
	></canvas>
</div>
