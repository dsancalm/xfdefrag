<script lang="ts">
	import FileIcon from '@lucide/svelte/icons/file';
	import Folder from '@lucide/svelte/icons/folder';
	import CircleCheck from '@lucide/svelte/icons/circle-check';
	import CircleX from '@lucide/svelte/icons/circle-x';
	import X from '@lucide/svelte/icons/x';
	import { Button } from '$lib/components/ui/button';
	import { Checkbox } from '$lib/components/ui/checkbox';
	import * as Select from '$lib/components/ui/select';
	import Frame from '$lib/components/Frame.svelte';
	import TopBar from '$lib/components/TopBar.svelte';
	import MapPanel from '$lib/components/MapPanel.svelte';
	import Facts from '$lib/components/Facts.svelte';
	import Side from '$lib/components/Side.svelte';
	import ErrorAlert from '$lib/components/ErrorAlert.svelte';
	import { app, problemText, releasedNote } from '$lib/app.svelte';
	import { largestFreeRun, parseCells } from '$lib/map';
	import { obstacles } from '$lib/queue';
	import { t, bytes } from '$lib/i18n/index.svelte';

	const a = $derived(app.analysis);
	const queue = $derived(app.copyQueue);
	const name = $derived(app.driveName);
	const target = $derived(a?.map ? largestFreeRun(parseCells(a.map.cells)) : null);
	const largest = $derived(a?.info.largest_free ?? 0);
	const blocked = $derived(a ? obstacles(queue, a.gaps, a.info.cluster_size, app.fs !== 'exFAT') : []);
	const ready = $derived(queue.length > 0 && blocked.every((b) => !b));
	// what the whole queue comes to: a heading and what to do about it
	const verdict = $derived.by(() => {
		if (!queue.length) return null;
		const several = queue.length > 1;
		if (ready)
			return several
				? [t('copy.fitAll', { n: queue.length }), t('copy.fitAllRest')]
				: [t('copy.fits'), t('copy.fitsRest', { a: bytes(largest) })];
		if (blocked.includes('too_large')) return [t('copy.tooLarge'), t('copy.tooLargeRest')];
		if (blocked.includes('same_name')) return [t('copy.sameName'), t('copy.sameNameRest')];
		return several
			? [t('copy.noFitAll'), t('copy.noFitAllRest')]
			: [t('copy.noFit'), t('copy.noFitRest', { a: bytes(largest) })];
	});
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

	<MapPanel map={a?.map ?? null} {target} empty={t('map.noData')}>
		{#if a}<Facts info={a.info} />{/if}
	</MapPanel>

	<Side>
		<h1 class="text-xl leading-7 font-semibold tracking-[-0.005em]">{t('copy.title')}</h1>
		<p class="mt-1 text-muted-foreground">{t('copy.lead')}</p>

		<div class="mt-5 flex flex-col gap-4">
			<div class="flex flex-col gap-1.5">
				<span class="font-medium">{t('copy.file')}</span>
				{#if queue.length}
					<ul class="max-h-64 overflow-y-auto rounded-md border border-input bg-background">
						{#each queue as f, i (f.path)}
							{@const why = blocked[i] ? t(`obstacle.${blocked[i]}`) : f.problem ? problemText(f.problem) : ''}
							<li class="grid grid-cols-[16px_minmax(0,1fr)_auto] gap-x-2.5 gap-y-0.5 px-3 py-2.5 not-first:border-t">
								<FileIcon class="mt-0.5 size-4 text-muted-foreground" />
								<b class="font-medium break-all">{f.name}</b>
								<button
									type="button"
									class="-m-1 cursor-pointer self-start rounded p-1 text-muted-foreground hover:text-foreground"
									aria-label={t('copy.remove', { a: f.name })}
									onclick={() => app.removeCopySource(f.path)}
								>
									<X class="size-4" />
								</button>
								<small class="col-start-2 text-xs text-muted-foreground">{t('copy.in', { a: bytes(f.size), b: f.dir })}</small>
								{#if why}<small class="col-start-2 text-xs text-destructive">{why}</small>{/if}
							</li>
						{/each}
					</ul>
					<Button variant="link" class="self-start text-[13px]" onclick={() => app.pickCopySources()}>{t('copy.add')}</Button>
				{:else}
					<Button variant="outline" class="justify-start" onclick={() => app.pickCopySources()}>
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
			{#if verdict}
				<p class="mb-2 grid grid-cols-[16px_1fr] gap-2.5 text-[13px] leading-[18px] text-muted-foreground">
					{#if ready}
						<CircleCheck class="mt-px size-4 text-primary" />
					{:else}
						<CircleX class="mt-px size-4 text-destructive" />
					{/if}
					<span><b class="font-medium text-foreground">{verdict[0]}</b> {verdict[1]}</span>
				</p>
			{/if}
			<Button size="lg" disabled={!ready} onclick={() => app.copy()}>{t('copy.go')}</Button>
		{/snippet}
	</Side>
</Frame>
