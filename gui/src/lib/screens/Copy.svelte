<script lang="ts">
	import FileIcon from '@lucide/svelte/icons/file';
	import Folder from '@lucide/svelte/icons/folder';
	import CircleCheck from '@lucide/svelte/icons/circle-check';
	import CircleX from '@lucide/svelte/icons/circle-x';
	import ChevronLeft from '@lucide/svelte/icons/chevron-left';
	import ChevronRight from '@lucide/svelte/icons/chevron-right';
	import { Button } from '$lib/components/ui/button';
	import { Checkbox } from '$lib/components/ui/checkbox';
	import * as Select from '$lib/components/ui/select';
	import Frame from '$lib/components/Frame.svelte';
	import TopBar from '$lib/components/TopBar.svelte';
	import MapPanel from '$lib/components/MapPanel.svelte';
	import Facts from '$lib/components/Facts.svelte';
	import Side from '$lib/components/Side.svelte';
	import ErrorAlert from '$lib/components/ErrorAlert.svelte';
	import { app, releasedNote } from '$lib/app.svelte';
	import { cellOf } from '$lib/gaps';
	import { t, bytes } from '$lib/i18n/index.svelte';

	const a = $derived(app.analysis);
	const src = $derived(app.copySource);
	const name = $derived(app.driveName);
	const gaps = $derived(app.copyGaps);
	const gap = $derived(app.copyGap);
	const nth = $derived(gaps.findIndex((g) => g.start === gap?.start));
	const target = $derived<[number, number] | null>(
		a?.map && gap ? [cellOf(gap.start, a.map.per), cellOf(gap.start + app.copyClusters - 1, a.map.per)] : null
	);
	// the cells of the gaps to choose from
	const marks = $derived.by(() => {
		if (!a?.map || gaps.length < 2) return null;
		const m = new Uint8Array(a.map.cells.length);
		for (const g of gaps) m.fill(1, cellOf(g.start, a.map.per), cellOf(g.start + g.len - 1, a.map.per) + 1);
		return m;
	});
	const largest = $derived(a?.info.largest_free ?? 0);
	const tooLarge = $derived(!!src && app.fs !== 'exFAT' && src.size >= 4 * 1024 ** 3);
	const fits = $derived(!!src && src.size <= largest);
	// once each: a damaged volume can hold two folders of the same name, and a
	// repeated key breaks the list
	const folders = $derived(['/', ...[...new Set(a?.folders)].sort((x, y) => x.localeCompare(y))]);
	const label = (f: string) => (f === '/' ? t('copy.root') : f);
	const mountNote = $derived(releasedNote(app.released));
</script>

<Frame>
	{#snippet top()}
		<TopBar back="top.analysis" onback={() => (app.screen = app.work ? 'result' : 'analysis')} />
	{/snippet}

	<MapPanel map={a?.map ?? null} {target} {marks} onpick={(c) => app.pickGapAt(c)} empty={t('map.noData')}>
		{#if a}<Facts info={a.info} />{/if}
	</MapPanel>

	<Side>
		<h1 class="text-xl leading-7 font-semibold tracking-[-0.005em]">{t('copy.title')}</h1>
		<p class="mt-1 text-muted-foreground">{t('copy.lead')}</p>

		<div class="mt-5 flex flex-col gap-4">
			<div class="flex flex-col gap-1.5">
				<span class="font-medium">{t('copy.file')}</span>
				{#if src}
					<div class="grid grid-cols-[16px_minmax(0,1fr)] gap-x-2.5 gap-y-0.5 rounded-md border border-input bg-background px-3 py-2.5">
						<FileIcon class="mt-0.5 size-4 text-muted-foreground" />
						<b class="font-medium break-all">{src.name}</b>
						<small class="col-start-2 text-xs text-muted-foreground">{t('copy.in', { a: bytes(src.size), b: src.dir })}</small>
					</div>
					<Button variant="link" class="self-start text-[13px]" onclick={() => app.pickCopySource()}>{t('copy.pickOther')}</Button>
				{:else}
					<Button variant="outline" class="justify-start" onclick={() => app.pickCopySource()}>
						<FileIcon class="text-muted-foreground" />{t('copy.pick')}
					</Button>
				{/if}
			</div>

			<div class="flex flex-col gap-1.5">
				<span id="dest-label" class="font-medium">{t('copy.dest', { a: name })}</span>
				<Select.Root type="single" bind:value={app.copyDest}>
					<Select.Trigger class="h-9 w-full border-input bg-background" aria-labelledby="dest-label">
						<span class="flex min-w-0 items-center gap-2.5">
							<Folder class="text-muted-foreground" /><span class="truncate">{label(app.copyDest)}</span>
						</span>
					</Select.Trigger>
					<Select.Content class="max-h-72">
						{#each folders as f (f)}
							<Select.Item value={f} label={label(f)}>{label(f)}</Select.Item>
						{/each}
					</Select.Content>
				</Select.Root>
			</div>

			{#if a && gap}
				<div class="flex flex-col gap-1.5">
					<span class="font-medium">{t('copy.gap')}</span>
					<div class="flex items-center gap-2">
						<p class="min-w-0 flex-1" aria-live="polite">
							{t('copy.gapOf', { a: bytes(gap.len * a.info.cluster_size) })}
							<small class="block text-xs text-muted-foreground">
								{gaps.length > 1 ? t('copy.gapNth', { n: nth + 1, m: gaps.length }) : t('copy.gapOnly')}
							</small>
						</p>
						{#if gaps.length > 1}
							<!-- aria-disabled: a disabled button would drop the focus at each end -->
							<Button variant="outline" size="icon" class="aria-disabled:opacity-50" aria-label={t('copy.gapPrev')} aria-disabled={nth === 0} onclick={() => app.stepGap(-1)}><ChevronLeft /></Button>
							<Button variant="outline" size="icon" class="aria-disabled:opacity-50" aria-label={t('copy.gapNext')} aria-disabled={nth === gaps.length - 1} onclick={() => app.stepGap(1)}><ChevronRight /></Button>
						{/if}
					</div>
					{#if gaps.length > 1}
						{#if app.copyGapAuto}
							<p class="text-xs text-muted-foreground">{t('copy.gapAuto')}</p>
						{:else}
							<Button variant="link" class="self-start text-[13px]" onclick={() => app.resetGap()}>{t('copy.gapReset')}</Button>
						{/if}
					{/if}
				</div>
			{/if}

			<label class="grid cursor-pointer grid-cols-[16px_1fr] items-start gap-x-2.5">
				<Checkbox bind:checked={app.copyOverwrite} class="mt-0.5" />
				<b class="font-medium">{t('copy.replace')}</b>
			</label>
		</div>

		{#if app.copyProblem}
			<div class="mt-4"><ErrorAlert title={t('copy.error')} problem={app.copyProblem} details={app.copyProblem.message} /></div>
			{#if mountNote}<p class="mt-3 text-muted-foreground">{mountNote}</p>{/if}
		{/if}

		{#snippet actions()}
			{#if src}
				<p class="mb-2 grid grid-cols-[16px_1fr] gap-2.5 text-[13px] leading-[18px] text-muted-foreground">
					{#if tooLarge}
						<CircleX class="mt-px size-4 text-destructive" />
						<span><b class="font-medium text-foreground">{t('copy.tooLarge')}</b> {t('copy.tooLargeRest')}</span>
					{:else if fits}
						<CircleCheck class="mt-px size-4 text-primary" />
						<span><b class="font-medium text-foreground">{t('copy.fits')}</b></span>
					{:else}
						<CircleX class="mt-px size-4 text-destructive" />
						<span><b class="font-medium text-foreground">{t('copy.noFit')}</b> {t('copy.noFitRest', { a: bytes(largest) })}</span>
					{/if}
				</p>
			{/if}
			<Button size="lg" disabled={!src || !fits || tooLarge} onclick={() => app.copy()}>{t('copy.go')}</Button>
		{/snippet}
	</Side>
</Frame>
