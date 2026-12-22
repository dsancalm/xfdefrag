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
	import Figures from '$lib/components/Figures.svelte';
	import Note from '$lib/components/Note.svelte';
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
			<Hand class="draw mb-3 size-9 text-muted-foreground" strokeWidth={1.5} />
		{:else if failed.length}
			<TriangleAlert class="draw mb-3 size-9 text-foreground" strokeWidth={1.5} />
		{:else}
			<CircleCheck class="draw mb-3 size-9 text-primary" strokeWidth={1.5} />
		{/if}

		{#if w.kind === 'copy'}
			<h1 class="text-title font-semibold">{stopped ? t('result.copyStopped') : failed.length ? t('result.copySome') : t('result.copyTitle')}</h1>
			<p class="mt-1 wrap-anywhere text-muted-foreground">
				{#if several}
					{t('result.copyQueue', { a: w.copied.length, b: w.copied.length + w.left.length, c: w.dest })}
					{#if w.undone}{t('result.copyUndone')}{/if}
					{#if stopped}{t('result.copyWaiting')}{/if}
				{:else if stopped}
					{t('result.copyStoppedLead')}
				{:else}
					{t('result.copyLead', { a: w.copied[0].name, b: w.dest })}
				{/if}
				{mountNote}
			</p>
			{#if w.copied.length}
				<Figures
					rows={[
						{ label: t('result.size'), value: bytes(w.copied.reduce((n, f) => n + f.size, 0)) },
						{ label: t('progress.time'), value: duration(w.elapsed) }
					]}
				/>
			{/if}
		{:else}
			<h1 class="text-title font-semibold">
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
				<Figures
					columns={[t('result.before'), t('result.now')]}
					rows={[
						{ label: t('result.fragFiles'), was: before.frag?.files ?? 0, value: nowFrag, format: num },
						{ label: t('result.holes'), was: before.info.free_pieces, value: after.info.free_pieces, format: num },
						{ label: t('result.largest'), was: before.info.largest_free, value: after.info.largest_free, format: bytes },
						{ label: t('result.copied'), value: bytes(w.result?.bytes_copied ?? 0) }
					]}
				/>
			{/if}
		{/if}

		<ul class="mt-5 flex flex-col gap-2.5">
			{#if w.recheck?.consistent}
				<li><Note icon={Check} tone="text-primary">{t('result.consistent')}</Note></li>
			{/if}
			{#each failed as f (f.path)}
				<li><Note icon={TriangleAlert}><b class="font-medium break-all text-foreground">{f.name}</b><br />{problemText(f.problem!)}</Note></li>
			{/each}
			{#if w.failed}
				<li><Note icon={TriangleAlert}>{tn(w.failed, 'result.failed1', 'result.failed')}</Note></li>
			{/if}
			{#if w.unread}
				<li><Note icon={TriangleAlert}>{t('result.unread')} {problemText(w.unread)}</Note></li>
			{/if}
		</ul>

		{#snippet actions()}
			{#if !a}
				<Button size="lg" onclick={() => app.analyze()}>{t('top.reanalyze')}</Button>
			{:else if stopped && w.kind === 'defrag'}
				<Button size="lg" onclick={() => app.makePlan()}>{t('result.resume')}</Button>
			{:else}
				<Button variant="outline" size="lg" onclick={() => app.openCopy()}>
					{w.kind !== 'copy' ? t('analysis.copy') : w.left.length ? t('result.copyRest') : t('result.copyAnother')}
				</Button>
			{/if}
		{/snippet}
	</Side>
</Frame>
