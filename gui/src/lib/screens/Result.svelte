<script lang="ts">
	import CircleCheck from '@lucide/svelte/icons/circle-check';
	import Hand from '@lucide/svelte/icons/hand';
	import Check from '@lucide/svelte/icons/check';
	import TriangleAlert from '@lucide/svelte/icons/triangle-alert';
	import { Button } from '$lib/components/ui/button';
	import Frame from '$lib/components/Frame.svelte';
	import TopBar from '$lib/components/TopBar.svelte';
	import MapPanel from '$lib/components/MapPanel.svelte';
	import Facts from '$lib/components/Facts.svelte';
	import Side from '$lib/components/Side.svelte';
	import { app, problemText, releasedNote } from '$lib/app.svelte';
	import { t, tn, num, bytes, duration } from '$lib/i18n/index.svelte';

	const w = $derived(app.work!);
	const a = $derived(app.analysis);
	const stopped = $derived(w.exit === 3);
	const several = $derived(w.copied.length + w.left.length > 1);
	const failed = $derived(w.left.filter((f) => f.problem));
	const before = $derived(w.before);
	const after = $derived(w.after);
	const nowFrag = $derived(after?.frag?.files ?? w.recheck?.fragmented ?? 0);
	const mountNote = $derived(releasedNote(w.released));
	const th = 'py-2 text-left text-[13px] font-normal text-muted-foreground';
	const td = 'py-2 pl-3 text-right font-medium whitespace-nowrap';
	const was = 'py-2 pl-3 text-right whitespace-nowrap text-muted-foreground';
</script>

<Frame>
	{#snippet top()}
		<TopBar back="top.drives" onback={() => app.backToDrives()} reanalyze />
	{/snippet}

	<MapPanel map={a?.map ?? null} empty={t('map.noData')}>
		{#if a}<Facts info={a.info} />{/if}
	</MapPanel>

	<Side>
		{#if stopped}
			<Hand class="mb-2.5 size-7 text-muted-foreground" />
		{:else if failed.length}
			<TriangleAlert class="mb-2.5 size-7 text-foreground" />
		{:else}
			<CircleCheck class="mb-2.5 size-7 text-primary" />
		{/if}

		{#if w.kind === 'copy'}
			<h1 class="text-xl leading-7 font-semibold tracking-[-0.005em]">{stopped ? t('result.copyStopped') : failed.length ? t('result.copySome') : t('result.copyTitle')}</h1>
			<p class="mt-1 text-muted-foreground">
				{#if several}
					{t('result.copyQueue', { a: w.copied.length, b: w.copied.length + w.left.length, c: app.copyDest })}
					{#if w.undone}{t('result.copyUndone')}{/if}
					{#if stopped}{t('result.copyWaiting')}{/if}
				{:else if stopped}
					{t('result.copyStoppedLead')}
				{:else}
					{t('result.copyLead', { a: w.copied[0].name, b: app.copyDest })}
				{/if}
				{mountNote}
			</p>
			{#if w.copied.length}
				<table class="mt-5 w-full border-collapse">
					<tbody>
						<tr><th class={th}>{t('result.size')}</th><td class={td}>{bytes(w.copied.reduce((n, f) => n + f.size, 0))}</td></tr>
						<tr class="border-t"><th class={th}>{t('progress.time')}</th><td class={td}>{duration(w.elapsed)}</td></tr>
					</tbody>
				</table>
			{/if}
		{:else}
			<h1 class="text-xl leading-7 font-semibold tracking-[-0.005em]">
				{stopped ? t('result.stoppedTitle') : nowFrag === 0 ? t('result.done0') : tn(nowFrag, 'result.done1', 'result.doneN')}
			</h1>
			<p class="mt-1 text-muted-foreground">
				{stopped
					? w.planChanged
						? t('result.planChanged')
						: t('result.stoppedLead', { a: duration(w.elapsed) })
					: t('result.lead', { a: duration(w.elapsed) })}
				{mountNote}
				{#if stopped}{t('result.canResume')}{/if}
			</p>

			{#if before && after}
				<table class="mt-5 w-full border-collapse">
					<thead>
						<tr><th></th><th class="pb-1.5 text-right text-xs font-normal text-muted-foreground">{t('result.before')}</th><th class="pb-1.5 text-right text-xs font-normal text-muted-foreground">{t('result.now')}</th></tr>
					</thead>
					<tbody>
						<tr><th class={th}>{t('result.fragFiles')}</th><td class={was}>{num(before.frag?.files ?? 0)}</td><td class={td}>{num(nowFrag)}</td></tr>
						<tr class="border-t"><th class={th}>{t('result.holes')}</th><td class={was}>{num(before.info.free_pieces)}</td><td class={td}>{num(after.info.free_pieces)}</td></tr>
						<tr class="border-t"><th class={th}>{t('result.largest')}</th><td class={was}>{bytes(before.info.largest_free)}</td><td class={td}>{bytes(after.info.largest_free)}</td></tr>
						<tr class="border-t"><th class={th}>{t('result.copied')}</th><td class={was}></td><td class={td}>{bytes(w.result?.bytes_copied ?? 0)}</td></tr>
					</tbody>
				</table>
			{/if}
		{/if}

		<ul class="mt-5 flex flex-col gap-2.5 text-[13px] leading-[18px] text-muted-foreground">
			{#if w.recheck?.consistent}
				<li class="grid grid-cols-[16px_1fr] gap-2.5"><Check class="mt-px size-4 text-primary" /><span>{t('result.consistent')}</span></li>
			{/if}
			{#each failed as f (f.path)}
				<li class="grid grid-cols-[16px_1fr] gap-2.5">
					<TriangleAlert class="mt-px size-4 text-foreground" />
					<span><b class="font-medium break-all text-foreground">{f.name}</b><br />{problemText(f.problem!)}</span>
				</li>
			{/each}
			{#if w.failed}
				<li class="grid grid-cols-[16px_1fr] gap-2.5"><TriangleAlert class="mt-px size-4 text-foreground" /><span>{tn(w.failed, 'result.failed1', 'result.failed')}</span></li>
			{/if}
		</ul>

		{#snippet actions()}
			{#if stopped && w.kind === 'defrag'}
				<Button size="lg" onclick={() => app.makePlan()}>{t('result.resume')}</Button>
			{:else}
				<Button variant="outline" size="lg" onclick={() => app.openCopy()}>
					{w.kind !== 'copy' ? t('analysis.copy') : w.left.length ? t('result.copyRest') : t('result.copyAnother')}
				</Button>
			{/if}
		{/snippet}
	</Side>
</Frame>
