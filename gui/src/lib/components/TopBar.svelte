<script lang="ts">
	import ChevronLeft from '@lucide/svelte/icons/chevron-left';
	import RefreshCw from '@lucide/svelte/icons/refresh-cw';
	import { Button } from '$lib/components/ui/button';
	import { app } from '$lib/app.svelte';
	import { t, bytes, type Key } from '$lib/i18n/index.svelte';

	let {
		back,
		onback,
		backDisabled = false,
		reanalyze = false
	}: { back: Key; onback: () => void; backDisabled?: boolean; reanalyze?: boolean } = $props();

	const d = $derived(app.drive);
	const name = $derived(app.analysis?.info.label || d?.label || t('drives.noName'));
	const size = $derived(d?.size || app.analysis?.info.total_bytes || 0);
</script>

<header class="flex h-[52px] items-center gap-3.5 border-b px-4">
	<Button variant="ghost" size="sm" class="pl-2" disabled={backDisabled} onclick={onback}>
		<ChevronLeft />{t(back)}
	</Button>
	<span class="h-5 w-px bg-border" aria-hidden="true"></span>
	<div class="flex min-w-0 items-baseline gap-3">
		<b class="truncate text-base font-semibold">{name}</b>
		{#if app.fs}<span class="text-[13px] text-muted-foreground">{app.fs}</span>{/if}
		{#if size}<span class="text-[13px] text-muted-foreground">{bytes(size)}</span>{/if}
		<span class="selectable truncate font-mono text-[13px] text-muted-foreground" title={d?.device}>{d?.device}</span>
	</div>
	{#if reanalyze}
		<div class="ml-auto flex items-center gap-2">
			<Button variant="ghost" size="sm" onclick={() => app.analyze()}>
				<RefreshCw class="size-3.5" />{t('top.reanalyze')}
			</Button>
		</div>
	{/if}
</header>
