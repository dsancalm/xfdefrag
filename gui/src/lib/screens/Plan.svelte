<script lang="ts">
	import HardDrive from '@lucide/svelte/icons/hard-drive';
	import Check from '@lucide/svelte/icons/check';
	import Hand from '@lucide/svelte/icons/hand';
	import TriangleAlert from '@lucide/svelte/icons/triangle-alert';
	import { Button } from '$lib/components/ui/button';
	import Frame from '$lib/components/Frame.svelte';
	import TopBar from '$lib/components/TopBar.svelte';
	import MapPanel from '$lib/components/MapPanel.svelte';
	import Facts from '$lib/components/Facts.svelte';
	import Side from '$lib/components/Side.svelte';
	import { app } from '$lib/app.svelte';
	import { t, tn, num, bytes } from '$lib/i18n/index.svelte';

	const a = $derived(app.analysis);
	const p = $derived(app.plan);
	const r = $derived(app.planResult);
	const moved = $derived((r?.defragmented ?? 0) + (r?.packed ?? 0));
</script>

<Frame>
	{#snippet top()}
		<TopBar back="top.analysis" onback={() => (app.screen = 'analysis')} backDisabled={app.busy} />
	{/snippet}

	<MapPanel map={a?.map ?? null} empty={t('map.reading')}>
		{#if a}<Facts info={a.info} />{/if}
	</MapPanel>

	{#if !p}
		<Side>
			<h1 class="text-xl leading-7 font-semibold">{t('plan.computing')}</h1>
			<p class="mt-1 text-muted-foreground">{t('plan.computingLead')}</p>
		</Side>
	{:else if p.nothing_to_do}
		<Side>
			<h1 class="text-xl leading-7 font-semibold">{t('plan.nothing')}</h1>
			<p class="mt-1 text-muted-foreground">{p.consolidate ? t('plan.nothingFree') : t('plan.nothingLead')}</p>
			{#snippet actions()}
				<Button variant="outline" size="lg" onclick={() => app.openCopy()}>{t('analysis.copy')}</Button>
			{/snippet}
		</Side>
	{:else}
		<Side>
			<h1 class="text-xl leading-7 font-semibold tracking-[-0.005em]">{t('plan.title')}</h1>
			<p class="mt-1 text-muted-foreground">{t('plan.lead')}</p>

			{#if r}
				<table class="mt-5 w-full border-collapse">
					<tbody>
						<tr><th class="py-2 text-left text-[13px] font-normal text-muted-foreground">{t('plan.files')}</th><td class="py-2 pl-3 text-right font-medium">{num(moved)}</td></tr>
						<tr class="border-t"><th class="py-2 text-left text-[13px] font-normal text-muted-foreground">{t('plan.bytes')}</th><td class="py-2 pl-3 text-right font-medium">{bytes(r.bytes_copied)}</td></tr>
						<tr class="border-t"><th class="py-2 text-left text-[13px] font-normal text-muted-foreground">{t('plan.steps')}</th><td class="py-2 pl-3 text-right font-medium">{num(r.steps)}</td></tr>
					</tbody>
				</table>
				<p class="mt-1.5 text-[13px] leading-[18px] text-muted-foreground">
					{#if r.packed}{t('plan.split', { a: num(r.defragmented), b: num(r.packed) })}{/if}
					{#if r.marked_contiguous}{' '}{t('plan.mark', { n: r.marked_contiguous })}{/if}
					{#if r.failed}{' '}{tn(r.failed, 'plan.failed1', 'plan.failed')}{/if}
				</p>
			{/if}

			<ul class="mt-6 flex flex-col gap-2.5 text-[13px] leading-[18px] text-muted-foreground">
				<li class="grid grid-cols-[16px_1fr] gap-2.5"><HardDrive class="mt-px size-4 text-foreground" /><span>{app.drive?.image ? t('plan.imageNote') : t('plan.unmount')}</span></li>
				<li class="grid grid-cols-[16px_1fr] gap-2.5"><Check class="mt-px size-4 text-foreground" /><span>{t('plan.verify')}</span></li>
				<li class="grid grid-cols-[16px_1fr] gap-2.5"><Hand class="mt-px size-4 text-foreground" /><span>{t('plan.stop')}</span></li>
				<li class="grid grid-cols-[16px_1fr] gap-2.5"><TriangleAlert class="mt-px size-4 text-foreground" /><span><b class="font-medium text-foreground">{t('plan.unplug')}</b> {t('plan.unplugRest')}</span></li>
			</ul>

			{#snippet actions()}
				<Button size="lg" onclick={() => app.defragment()}>{t('plan.go')}</Button>
			{/snippet}
		</Side>
	{/if}
</Frame>
