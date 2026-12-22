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
	import Figures from '$lib/components/Figures.svelte';
	import Note from '$lib/components/Note.svelte';
	import Side from '$lib/components/Side.svelte';
	import { app } from '$lib/app.svelte';
	import { t, tn, num, bytes } from '$lib/i18n/index.svelte';

	const a = $derived(app.analysis);
	const p = $derived(app.plan);
	const r = $derived(app.planResult);
	// also a plan without a single step: the free space cannot be gathered more,
	// or no file in pieces fits anywhere
	const nothing = $derived(p?.nothing_to_do || (r && !r.steps && !r.marked_contiguous));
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
			<h1 class="text-title font-semibold">{t('plan.computing')}</h1>
			<p class="mt-1 text-muted-foreground">{t('plan.computingLead')}</p>
		</Side>
	{:else if nothing}
		<Side>
			<h1 class="text-title font-semibold">{r?.failed ? t('plan.stuck') : t('plan.nothing')}</h1>
			<p class="mt-1 text-muted-foreground">
				{#if r?.failed}
					{tn(r.failed, 'plan.failed1', 'plan.failed')} {t('plan.stuckRest')}
				{:else}
					{app.consolidate ? t('plan.nothingFree') : t('plan.nothingLead')}
				{/if}
			</p>
			{#snippet actions()}
				{#if !r?.failed}
					<Button variant="outline" size="lg" onclick={() => app.openCopy()}>{t('analysis.copy')}</Button>
				{/if}
			{/snippet}
		</Side>
	{:else}
		<Side>
			<h1 class="text-title font-semibold">{t('plan.title')}</h1>
			<p class="mt-1 text-muted-foreground">{t('plan.lead')}</p>

			{#if r}
				<Figures
					rows={[
						{ label: t('plan.files'), value: num(r.defragmented) },
						...(r.packed ? [{ label: t('plan.packed'), value: num(r.packed) }] : []),
						{ label: t('plan.bytes'), value: bytes(r.bytes_copied) },
						{ label: t('plan.steps'), value: num(r.steps) }
					]}
				/>
				<p class="mt-1.5 text-[13px] leading-[18px] text-muted-foreground">
					{#if r.marked_contiguous}{' '}{tn(r.marked_contiguous, 'plan.mark1', 'plan.mark')}{/if}
					{#if r.failed}{' '}{tn(r.failed, 'plan.failed1', 'plan.failed')}{/if}
				</p>
			{/if}

			<ul class="mt-6 flex flex-col gap-2.5">
				<li><Note icon={HardDrive}>{app.drive?.image ? t('plan.imageNote') : t('plan.unmount')}</Note></li>
				<li><Note icon={Check}>{t('plan.verify')}</Note></li>
				<li><Note icon={Hand}>{t('plan.stop')}</Note></li>
				<li><Note icon={TriangleAlert}><b class="font-medium text-foreground">{t('plan.unplug')}</b> {t('plan.unplugRest')}</Note></li>
			</ul>

			{#snippet actions()}
				<Button size="lg" onclick={() => app.defragment()}>{t('plan.go')}</Button>
			{/snippet}
		</Side>
	{/if}
</Frame>
