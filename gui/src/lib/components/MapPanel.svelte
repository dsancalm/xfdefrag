<script module lang="ts">
	/** The last map shown, and of which drive. The next screen's map starts from
	 * it: between screens only what changed on the drive moves. */
	let last: { device?: string; cells?: Uint8Array } = {};
</script>

<script lang="ts">
	// Left side of the window: the drive map with its legend, and below it
	// whatever the screen adds (the volume's figures, a warning).
	import type { Snippet } from 'svelte';
	import ClusterMap from './ClusterMap.svelte';
	import Legend from './Legend.svelte';
	import { app } from '$lib/app.svelte';
	import { parseCells, type Swatch } from '$lib/map';
	import { t, blockSize, type Key } from '$lib/i18n/index.svelte';
	import type { MapEv } from '$lib/api';

	let {
		map,
		cells = undefined,
		live = false,
		targets = [],
		marks = null,
		onpick = undefined,
		empty = '',
		scan = false,
		children
	}: {
		map: MapEv | null;
		cells?: string;
		live?: boolean;
		targets?: [number, number][];
		marks?: Uint8Array | null;
		onpick?: (cell: number) => void;
		empty?: string;
		/** the drive is being read */
		scan?: boolean;
		children?: Snippet;
	} = $props();

	const shown = $derived(cells || map?.cells || '');
	// of the drive too, not only of this moment: the legend stays still
	const system = $derived(shown.includes('3') || !!map?.cells.includes('3'));
	const legend = $derived.by(() => {
		const out: { cls: Swatch; key: Key }[] = [];
		const compact = live || targets.length > 0;
		out.push({ cls: 1, key: 'cls.1' }, { cls: 2, key: 'cls.2' }, { cls: 0, key: 'cls.0' });
		if (system) out.push({ cls: 3, key: compact ? 'cls.3' : 'cls.3long' });
		if (live) out.push({ cls: 4, key: 'cls.4' }, { cls: 5, key: 'cls.5' });
		if (targets.length) out.push({ cls: 't', key: targets.length > 1 ? 'cls.tn' : 'cls.t' });
		if (marks) out.push({ cls: 'g', key: 'cls.g' });
		return out;
	});
	const blank = new Uint8Array(2048);
	const cellsShown = $derived(shown ? parseCells(shown) : blank);
	// svelte-ignore state_referenced_locally (only where it starts)
	const from = last.device === app.drive?.device ? last.cells : undefined;
	$effect(() => {
		last = { device: app.drive?.device, cells: cellsShown };
	});
</script>

<section class="flex min-h-0 flex-col overflow-y-auto pt-2 pr-5 pb-6 pl-6">
	<div class="mb-2.5 flex items-baseline justify-between">
		<h2 class="text-sm font-semibold">{t('map.title')}</h2>
		{#if map}
			<span class="text-xs text-muted-foreground">{t('map.cell', { a: blockSize(map.per * map.cluster_size) })}</span>
		{/if}
	</div>
	<div class="relative rounded-xl bg-map-well p-3 inset-ring inset-ring-foreground/5">
		<ClusterMap
			cells={cellsShown}
			{from}
			{targets}
			{marks}
			{onpick}
			scan={scan && !shown}
			{live}
			dim={!shown && !scan}
			label={shown ? t('map.aria', { a: app.driveName }) : empty}
		/>
		{#if !shown}
			<p class="absolute inset-0 grid place-items-center"><span class="rounded-full bg-card px-4 py-1.5 text-muted-foreground shadow-panel">{empty}</span></p>
		{/if}
	</div>
	{#if shown}
		<Legend items={legend} />
	{/if}
	{@render children?.()}
</section>
