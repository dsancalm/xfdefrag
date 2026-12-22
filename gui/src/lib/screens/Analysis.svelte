<script lang="ts">
	import Info from '@lucide/svelte/icons/info';
	import TriangleAlert from '@lucide/svelte/icons/triangle-alert';
	import CircleCheck from '@lucide/svelte/icons/circle-check';
	import * as Alert from '$lib/components/ui/alert';
	import { Button } from '$lib/components/ui/button';
	import { Checkbox } from '$lib/components/ui/checkbox';
	import Frame from '$lib/components/Frame.svelte';
	import TopBar from '$lib/components/TopBar.svelte';
	import MapPanel from '$lib/components/MapPanel.svelte';
	import Facts from '$lib/components/Facts.svelte';
	import Side from '$lib/components/Side.svelte';
	import ErrorAlert from '$lib/components/ErrorAlert.svelte';
	import { app, base, dirOf, releasedNote } from '$lib/app.svelte';
	import { t, tn, bytes, blockSize } from '$lib/i18n/index.svelte';

	const a = $derived(app.analysis);
	const frag = $derived(a?.frag);
	const nFiles = $derived(frag?.files ?? 0);
	let all = $state(false);
	const list = $derived((a?.files ?? []).filter((f) => f.pieces > 1));
	const shown = $derived(all ? list : list.slice(0, 5));
	const mountNote = $derived(releasedNote(app.released));
	const fixed = $derived(app.repaired);
	const made = $derived(app.formatted);
</script>

<Frame>
	{#snippet top()}
		<TopBar back="top.drives" onback={() => app.backToDrives()} backDisabled={app.busy} reanalyze={!!a && !app.busy} />
	{/snippet}

	<MapPanel map={a?.map ?? null} empty={app.busy ? t('map.reading') : t('map.noData')} scan={app.busy}>
		{#if a}<Facts info={a.info} />{/if}
	</MapPanel>

	{#if app.problem}
		<Side>
			<ErrorAlert
				title={app.problemDuringWork ? t('error.work') : t('error.read')}
				problem={app.problem}
				details={app.details}
			/>
			{#if app.copyCut}<p class="mt-3 text-muted-foreground">{t('copy.cut', { a: app.copyCut.done, b: app.copyCut.of })}</p>{/if}
			{#if mountNote}<p class="mt-3 text-muted-foreground">{mountNote}</p>{/if}
			{#snippet actions()}
				{#if app.problem?.code !== 'image_on_fat'}
					<Button size="lg" onclick={() => app.analyze()}>{app.problemDuringWork ? t('top.reanalyze') : t('error.retry')}</Button>
					<!-- only for what a format mends: an old FAT16, a damaged or half-formatted volume; one with no
					     FAT or exFAT boot sector it cannot (the engine finds no volume there) -->
					{#if ['old_fat', 'unsupported', 'inconsistent', 'io'].includes(app.problem?.code ?? '')}
						<Button variant="outline" onclick={() => app.openFormat()}>{t('analysis.format')}</Button>
					{/if}
				{/if}
			{/snippet}
		</Side>
	{:else if !a || app.busy}
		<Side>
			<h1 class="text-title font-semibold">{t('analysis.reading')}</h1>
			<p class="mt-1 text-muted-foreground">{t('analysis.readingLead')}</p>
		</Side>
	{:else}
		<Side>
			<h1 class="text-title font-semibold">
				{nFiles === 0 ? t('analysis.title0') : tn(nFiles, 'analysis.title1', 'analysis.title')}
			</h1>
			<p class="mt-1 text-muted-foreground">
				{#if !nFiles}{t('analysis.lead0')}{/if}
				{#if frag?.folders}{tn(frag.folders, 'analysis.folders1', 'analysis.folders')}{/if}
				<!-- files and folders together -->
				{#if frag?.pieces}{t('analysis.lead', { a: bytes(frag.bytes), n: frag.pieces })}{/if}
			</p>

			{#if fixed}
				<Alert.Root class="mt-4">
					<CircleCheck />
					<Alert.Title>{t('repaired.title')}</Alert.Title>
					<Alert.Description>
						{fixed.system_changed ? t('repaired.kept') : fixed.rolled_back ? t('repaired.undone') : t('repaired.done')}
						{#if fixed.released_clusters}{' '}{t('repaired.freed')}{/if}
					</Alert.Description>
				</Alert.Root>
			{/if}

			{#if made}
				<Alert.Root class="mt-4">
					<CircleCheck />
					<Alert.Title>{t('formatted.title')}</Alert.Title>
					<Alert.Description>{t('formatted.body', { a: made.fs, b: blockSize(made.cluster_size) })}</Alert.Description>
				</Alert.Root>
			{/if}

			{#if a.badSectors}
				<Alert.Root variant="warning" class="mt-4">
					<TriangleAlert />
					<Alert.Title>{t('analysis.badTitle')}</Alert.Title>
					<Alert.Description>{t('analysis.badBody')}</Alert.Description>
				</Alert.Root>
			{/if}

			{#if a.info.media === 'solid'}
				<Alert.Root class="mt-4">
					<Info />
					<Alert.Title>{t('analysis.solidTitle')}</Alert.Title>
					<Alert.Description>{t('analysis.solidBody')}</Alert.Description>
				</Alert.Root>
			{/if}

			{#if list.length}
				<h2 class="mt-6 mb-2 text-sm font-semibold">{t('analysis.top')}</h2>
				<!-- not keyed by path: a damaged volume can repeat one -->
				<ul>
					{#each shown as f}
						<li class="grid grid-cols-[minmax(0,1fr)_auto] gap-x-3 border-t py-2 first:border-t-0">
							<span class="truncate font-medium" title={f.path}>{base(f.path)}</span>
							<span class="col-start-1 truncate text-xs text-muted-foreground">{dirOf(f.path)}</span>
							<span class="col-start-2 row-span-2 row-start-1 self-center text-right">
								<b class="block font-semibold text-destructive">{t('analysis.pieces', { n: f.pieces })}</b>
								<small class="text-xs text-muted-foreground">{bytes(f.size)}</small>
							</span>
						</li>
					{/each}
				</ul>
				{#if list.length > 5}
					<Button variant="link" class="mt-2 self-start text-[13px]" onclick={() => (all = !all)}>
						{all ? t('analysis.seeFewer') : t('analysis.seeAll', { n: list.length })}
					</Button>
					{#if all && frag && frag.listed < frag.files + frag.folders}
						<p class="mt-1 text-xs text-muted-foreground">{t('analysis.listed', { n: frag.listed })}</p>
					{/if}
				{/if}
			{/if}

			{#snippet actions()}
				<label class="mb-2 grid grid-cols-[16px_1fr] items-start gap-x-2.5 gap-y-1">
					<Checkbox bind:checked={app.consolidate} disabled={app.busy} class="mt-0.5" />
					<b class="font-medium">{t('analysis.consolidate')}</b>
					<small class="col-start-2 text-[13px] leading-[18px] text-muted-foreground">{t('analysis.consolidateHelp')}</small>
				</label>
				<Button size="lg" disabled={app.busy} onclick={() => app.makePlan()}>{t('analysis.defrag')}</Button>
				<Button variant="outline" disabled={app.busy} onclick={() => app.openCopy()}>{t('analysis.copy')}</Button>
				<Button variant="ghost" disabled={app.busy} onclick={() => app.openFormat()}>{t('analysis.format')}</Button>
			{/snippet}
		</Side>
	{/if}
</Frame>
