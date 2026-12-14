<script lang="ts">
	import type { Info } from '$lib/api';
	import { t, tn, bytes, blockSize, percent } from '$lib/i18n/index.svelte';

	let { info }: { info: Info } = $props();
	const used = $derived(info.total_bytes - info.free_bytes);
	const freeNote = $derived(
		info.free_bytes === 0
			? t('facts.noHole')
			: info.free_pieces <= 1
				? t('facts.oneHole')
				: t('facts.holes', { n: info.free_pieces, a: bytes(info.largest_free) })
	);
</script>

<dl class="mt-6 grid grid-cols-[minmax(0,1fr)_minmax(0,.8fr)_minmax(0,1fr)_minmax(0,1.3fr)] border-t">
	<div class="pt-2.5 pr-3">
		<dt class="text-xs text-muted-foreground">{t('facts.capacity')}</dt>
		<dd class="mt-0.5 font-medium">
			{bytes(info.total_bytes)}
			<small class="block text-xs font-normal text-muted-foreground">{t('facts.clusters', { a: blockSize(info.cluster_size) })}</small>
		</dd>
	</div>
	<div class="pt-2.5 pr-3">
		<dt class="text-xs text-muted-foreground">{t('facts.used')}</dt>
		<dd class="mt-0.5 font-medium">
			{bytes(used)}
			<small class="block text-xs font-normal text-muted-foreground">{percent(info.total_bytes ? used / info.total_bytes : 0)}</small>
		</dd>
	</div>
	<div class="pt-2.5 pr-3">
		<dt class="text-xs text-muted-foreground">{t('facts.content')}</dt>
		<dd class="mt-0.5 font-medium">
			{tn(info.files, 'facts.files1', 'facts.files')}
			<small class="block text-xs font-normal text-muted-foreground">{tn(info.folders, 'facts.folders1', 'facts.folders')}</small>
		</dd>
	</div>
	<div class="pt-2.5 pr-3">
		<dt class="text-xs text-muted-foreground">{t('facts.free')}</dt>
		<dd class="mt-0.5 font-medium">
			{bytes(info.free_bytes)}
			<small class="block text-xs font-normal text-muted-foreground">{freeNote}</small>
		</dd>
	</div>
</dl>
