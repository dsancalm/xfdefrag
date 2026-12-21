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
	const name = $derived(app.driveName);
	const size = $derived(d?.size || app.analysis?.info.total_bytes || 0);
</script>

<header class="flex items-center gap-3 pr-5 pl-3">
	<Button variant="ghost" size="sm" class="pl-2" disabled={backDisabled} onclick={onback}>
		<ChevronLeft />{t(back)}
	</Button>
	<span class="h-5 w-px shrink-0 bg-border" aria-hidden="true"></span>
	<div class="flex min-w-0 items-baseline gap-3">
		<b class="truncate text-base font-semibold" title={name}>{name}</b>
		{#if app.fs}<span class="shrink-0 text-[13px] text-muted-foreground">{app.fs}</span>{/if}
		{#if size}<span class="shrink-0 text-[13px] text-muted-foreground">{bytes(size)}</span>{/if}
		<!-- gives way first: the drive list has it too -->
		<span class="selectable min-w-0 shrink-[99] truncate font-mono text-[13px] text-muted-foreground max-[960px]:hidden" title={d?.device}>{d?.device}</span>
	</div>
	{#if reanalyze}
		<div class="ml-auto flex shrink-0 items-center gap-2">
			<Button variant="ghost" size="sm" onclick={() => app.analyze()}>
				<RefreshCw class="size-3.5" />{t('top.reanalyze')}
			</Button>
		</div>
	{/if}
</header>
