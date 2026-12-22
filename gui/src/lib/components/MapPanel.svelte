<script lang="ts">
	// Left side of the window: the drive map with its legend, and below it
	// whatever the screen adds (the volume's figures, a warning).
	import type { Snippet } from 'svelte';
	import ClusterMap from './ClusterMap.svelte';
	import Legend from './Legend.svelte';
	import { t, blockSize, type Key } from '$lib/i18n/index.svelte';
	import type { MapEv } from '$lib/api';
	import type { Swatch } from '$lib/map';

	let {
		map,
		cells = undefined,
		live = false,
		target = null,
		marks = null,
		onpick = undefined,
		empty = '',
		children
	}: {
		map: MapEv | null;
		cells?: string;
		live?: boolean;
		target?: [number, number] | null;
		marks?: Uint8Array | null;
		onpick?: (cell: number) => void;
		empty?: string;
		children?: Snippet;
	} = $props();

	const shown = $derived(cells || map?.cells || '');
	const present = $derived(new Set(shown));
	const legend = $derived.by(() => {
		const out: { cls: Swatch; key: Key }[] = [];
		const compact = live || !!target;
		out.push({ cls: 1, key: 'cls.1' }, { cls: 2, key: 'cls.2' }, { cls: 0, key: 'cls.0' });
		if (present.has('3')) out.push({ cls: 3, key: compact ? 'cls.3' : 'cls.3long' });
		if (live) out.push({ cls: 4, key: 'cls.4' }, { cls: 5, key: 'cls.5' });
		if (target) out.push({ cls: 't', key: 'cls.t' });
		if (marks) out.push({ cls: 'g', key: 'cls.g' });
		return out;
	});
	const blank = '0'.repeat(2048);
</script>

<section class="flex min-h-0 flex-col overflow-y-auto px-6 pt-5 pb-6">
	<div class="mb-2.5 flex items-baseline justify-between">
		<h2 class="text-sm font-semibold">{t('map.title')}</h2>
		{#if map}
			<span class="text-xs text-muted-foreground">{t('map.cell', { a: blockSize(map.per * map.cluster_size) })}</span>
		{/if}
	</div>
	<div class="relative rounded-lg bg-map-well p-2">
		{#if shown}
			<ClusterMap cells={shown} {target} {marks} {onpick} label={t('map.aria', { a: t('map.title') })} />
		{:else}
			<ClusterMap cells={blank} dim label={empty} />
			<p class="absolute inset-0 grid place-items-center text-muted-foreground">{empty}</p>
		{/if}
	</div>
	{#if shown}
		<Legend items={legend} />
	{/if}
	{@render children?.()}
</section>
