<script lang="ts">
	import { tick } from 'svelte';
	import FileIcon from '@lucide/svelte/icons/file';
	import Folder from '@lucide/svelte/icons/folder';
	import CircleCheck from '@lucide/svelte/icons/circle-check';
	import CircleX from '@lucide/svelte/icons/circle-x';
	import ChevronLeft from '@lucide/svelte/icons/chevron-left';
	import ChevronRight from '@lucide/svelte/icons/chevron-right';
	import TriangleAlert from '@lucide/svelte/icons/triangle-alert';
	import X from '@lucide/svelte/icons/x';
	import * as Alert from '$lib/components/ui/alert';
	import { Button } from '$lib/components/ui/button';
	import { Checkbox } from '$lib/components/ui/checkbox';
	import * as Select from '$lib/components/ui/select';
	import Frame from '$lib/components/Frame.svelte';
	import TopBar from '$lib/components/TopBar.svelte';
	import MapPanel from '$lib/components/MapPanel.svelte';
	import Facts from '$lib/components/Facts.svelte';
	import Note from '$lib/components/Note.svelte';
	import Side from '$lib/components/Side.svelte';
	import ErrorAlert from '$lib/components/ErrorAlert.svelte';
	import { flip } from 'svelte/animate';
	import { glide } from '$lib/motion';
	import { app, problemText, releasedNote } from '$lib/app.svelte';
	import { cellOf } from '$lib/gaps';
	import { t, bytes } from '$lib/i18n/index.svelte';

	const a = $derived(app.analysis);
	const queue = $derived(app.copyQueue);
	const name = $derived(app.driveName);
	const gaps = $derived(app.copyGaps);
	const gap = $derived(app.copyGap);
	const nth = $derived(gaps.findIndex((g) => g.start === gap?.start));
	const places = $derived(app.copyPlaces);
	// where the files go: the gap chosen for one, the places foreseen for several
	const targets = $derived.by(() => {
		const per = a?.map?.per;
		if (!per) return [];
		const go = gap ? [{ start: gap.start, len: app.copyClusters }] : places.filter((p) => p.start);
		return go.map((p): [number, number] => [cellOf(p.start, per), cellOf(p.start + p.len - 1, per)]);
	});
	// the cells of the gaps to choose from
	const marks = $derived.by(() => {
		if (!a?.map || gaps.length < 2) return null;
		const m = new Uint8Array(a.map.cells.length);
		for (const g of gaps) m.fill(1, cellOf(g.start, a.map.per), cellOf(g.start + g.len - 1, a.map.per) + 1);
		return m;
	});
	const largest = $derived(a?.info.largest_free ?? 0);
	// the first file that cannot go
	const stopped = $derived(places.findIndex((p) => p.obstacle));
	const ready = $derived(queue.length > 0 && stopped < 0);
	// what the whole queue comes to: a heading and what to do about it
	const verdict = $derived.by(() => {
		if (!queue.length) return null;
		if (queue.length === 1) {
			if (ready) return [t('copy.fits'), ''];
			return places[0]?.obstacle === 'too_large'
				? [t('copy.tooLarge'), t('copy.tooLargeRest')]
				: [t('copy.noFit'), t('copy.noFitRest', { a: bytes(largest) })];
		}
		if (ready) return [t('copy.fitAll', { n: queue.length }), t('copy.fitAllRest')];
		const no = places[stopped]?.obstacle;
		return no ? [`${queue[stopped].name}:`, t(`stops.${no}`)] : null;
	});
	// once each: a damaged volume can hold two folders of the same name, and a
	// repeated key breaks the list
	const folders = $derived(['/', ...[...new Set(a?.folders)].sort((x, y) => x.localeCompare(y))]);
	const label = (f: string) => (f === '/' ? t('copy.root') : f);
	let pickButton = $state<HTMLElement | null>(null);
	/** Takes a file out; the focus goes on to its neighbour, not to nowhere. */
	async function remove(e: MouseEvent, path: string) {
		const li = (e.currentTarget as HTMLElement).closest('li');
		(li?.nextElementSibling ?? li?.previousElementSibling)?.querySelector('button')?.focus();
		app.removeCopySource(path);
		await tick();
		pickButton?.focus(); // there only when the queue is empty
	}
	const mountNote = $derived(releasedNote(app.released));
</script>

<Frame>
	{#snippet top()}
		<TopBar back={app.work ? 'top.result' : 'top.analysis'} onback={() => (app.screen = app.work ? 'result' : 'analysis')} />
	{/snippet}

	<MapPanel map={a?.map ?? null} {targets} {marks} onpick={(c) => app.pickGapAt(c)} empty={t('map.noData')}>
		{#if a}<Facts info={a.info} />{/if}
	</MapPanel>

	<Side>
		<h1 class="text-title font-semibold">{t('copy.title')}</h1>
		<p class="mt-1 text-muted-foreground">{t('copy.lead')}</p>

		<!-- first: under the form it could be out of view -->
		{#if app.copyProblem}
			<div class="mt-4"><ErrorAlert title={t('copy.error')} problem={app.copyProblem} details={app.copyProblem.message} /></div>
			{#if mountNote}<p class="mt-3 text-muted-foreground">{mountNote}</p>{/if}
		{:else if queue.length && !app.work && queue.every((f) => f.problem)}
			<Alert.Root variant="destructive" class="mt-4"><TriangleAlert /><Alert.Title>{t('copy.none')}</Alert.Title></Alert.Root>
		{/if}

		{#if app.copyCut}<p class="mt-3 text-muted-foreground">{t('copy.cut', { a: app.copyCut.done, b: app.copyCut.of })}</p>{/if}

		<div class="mt-5 flex flex-col gap-4">
			<div class="flex flex-col gap-1.5">
				<span class="font-medium">{t('copy.file')}</span>
				{#if queue.length}
					<ul class="max-h-48 overflow-y-auto overscroll-contain rounded-md border border-input bg-background">
						{#each queue as f, i (f.path)}
							{@const no = places[i]?.obstacle}
							{@const why = no ? t(`obstacle.${no}`) : f.problem ? problemText(f.problem) : ''}
							<li animate:flip={glide()} class="grid animate-rise motion-reduce:animate-none grid-cols-[16px_minmax(0,1fr)_auto] gap-x-2.5 gap-y-0.5 px-3 py-2.5 not-first:border-t">
								<FileIcon class="mt-0.5 size-4 text-muted-foreground" />
								<b class="font-medium break-all">{f.name}</b>
								<button
									type="button"
									class="-m-1 self-start rounded p-1 text-muted-foreground hover:text-foreground"
									aria-label={t('copy.remove', { a: f.name })}
									onclick={(e) => remove(e, f.path)}
								>
									<X class="size-4" />
								</button>
								<small class="col-start-2 text-xs wrap-anywhere text-muted-foreground">{t('copy.in', { a: bytes(f.size), b: f.dir })}</small>
								{#if why}<small class="col-start-2 text-xs text-destructive">{why}</small>{/if}
							</li>
						{/each}
					</ul>
					<Button variant="link" class="self-start text-[13px]" onclick={() => app.pickCopySources()}>{t('copy.add')}</Button>
				{:else}
					<Button bind:ref={pickButton} variant="outline" class="justify-start" onclick={() => app.pickCopySources()}>
						<FileIcon class="text-muted-foreground" />{t('copy.pick')}
					</Button>
				{/if}
			</div>

			<div class="flex flex-col gap-1.5">
				<span id="dest-label" class="font-medium">{t('copy.dest', { a: name })}</span>
				<Select.Root type="single" bind:value={app.copyDest} onValueChange={() => app.forgetCopyProblems()}>
					<Select.Trigger aria-labelledby="dest-label">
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

			<label class="grid grid-cols-[16px_1fr] items-start gap-x-2.5">
				<Checkbox bind:checked={app.copyOverwrite} onCheckedChange={() => app.forgetCopyProblems()} class="mt-0.5" />
				<b class="font-medium">{t('copy.replace')}</b>
			</label>
		</div>

		{#snippet actions()}
			{#if verdict}
				<div class="mb-2">
					<Note icon={ready ? CircleCheck : CircleX} tone={ready ? 'text-primary' : 'text-destructive'}>
						<b class="font-medium break-all text-foreground">{verdict[0]}</b> {verdict[1]}
					</Note>
				</div>
			{/if}
			<!-- a double click on "Back to the queue" ends here, on the same spot -->
			<Button size="lg" disabled={!ready} onclick={(e) => e.detail < 2 && app.copy()}>{t('copy.go')}</Button>
		{/snippet}
	</Side>
</Frame>
