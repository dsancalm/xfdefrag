<script lang="ts">
	import Square from '@lucide/svelte/icons/square';
	import TriangleAlert from '@lucide/svelte/icons/triangle-alert';
	import { Button } from '$lib/components/ui/button';
	import { Progress } from '$lib/components/ui/progress';
	import * as Alert from '$lib/components/ui/alert';
	import Frame from '$lib/components/Frame.svelte';
	import TopBar from '$lib/components/TopBar.svelte';
	import MapPanel from '$lib/components/MapPanel.svelte';
	import Figures from '$lib/components/Figures.svelte';
	import Side from '$lib/components/Side.svelte';
	import { app, base, dirOf } from '$lib/app.svelte';
	import { t, num, bytes, duration, percent, roughly, type Key } from '$lib/i18n/index.svelte';

	const p = $derived(app.progress);
	const dry = $derived(app.planResult);
	const copying = $derived(app.kind === 'copy');
	// Percentage: bytes copied over those of the dry run (defrag) or of the whole queue (copy).
	const total = $derived(copying ? (p?.bytes_total ?? 0) : (dry?.bytes_copied ?? 0));
	const done = $derived(p?.bytes_copied ?? 0);
	const marking = $derived(p?.phase === 'mark_contiguous' && !!p.items);
	const pct = $derived(
		p?.phase === 'done' && !app.stopping
			? 100
			: total
				? Math.min(99, Math.floor((done / total) * 100))
				: marking // there was nothing to move
					? Math.floor(((p!.item! - 1) / p!.items!) * 100)
					: 0
	);
	// The clock is the window's: while the drive takes in what was written the
	// engine says nothing, and the speed of before is no longer true.
	let now = $state(performance.now());
	$effect(() => {
		const id = setInterval(() => (now = performance.now()), 500);
		return () => clearInterval(id);
	});
	const speed = $derived(p && now - app.copiedAt < 3000 ? app.speed : 0);
	// undoing the last move, or reading the drive again: nobody knows how long
	const left = $derived(app.stopping || app.finishing || p?.phase === 'done' ? null : app.left);
	const phaseKey = $derived(`phase.${p?.phase ?? 'start'}` as Key);
	const path = $derived(copying ? app.copyName : (p?.path ?? ''));
	const where = $derived(copying ? app.copyDest : dirOf(p?.path ?? ''));
	const figures = $derived([
		...(!copying
			? [
					...(marking
						? [{ label: t('progress.marked'), value: t('progress.ofN', { a: num(p!.item! - 1), b: num(p!.items!) }) }]
						: dry?.defragmented
							? [{ label: t('progress.files'), value: t('progress.ofN', { a: num(p?.files_done ?? 0), b: num(dry.defragmented) }) }]
							: []),
					{ label: t('progress.step'), value: t('progress.ofN', { a: num(p?.steps ?? 0), b: num(dry?.steps ?? 0) }) }
				]
			: app.copyCount > 1
				? [{ label: t('progress.file'), value: t('progress.ofN', { a: num(app.copyAt + 1), b: num(app.copyCount) }) }]
				: []),
		{ label: t('progress.speed'), value: speed ? t('progress.perSec', { a: bytes(speed) }) : '–' },
		{ label: t('progress.elapsed'), value: duration(Math.max(0, now - app.startedAt) / 1000) },
		{ label: t('progress.left'), value: left ? roughly(left) : '–' }
	]);
</script>

<Frame>
	{#snippet top()}
		<TopBar back="top.drives" onback={() => {}} backDisabled />
	{/snippet}

	<MapPanel map={app.analysis?.map ?? null} cells={app.cells} live>
		<Alert.Root variant="warning" class="mt-6">
			<TriangleAlert />
			<Alert.Title>{t('progress.unplugTitle')}</Alert.Title>
			<Alert.Description>{t('progress.unplugBody')}</Alert.Description>
		</Alert.Root>
	</MapPanel>

	<Side>
		<h1 class="text-title font-semibold">
			{app.stopping ? t('progress.stoppingTitle') : copying ? t('progress.copyTitle') : t('progress.title')}
		</h1>
		<div class="mt-5 mb-2 flex items-baseline justify-between">
			<b class="text-5xl leading-12 font-semibold tracking-[-0.025em]">{percent(pct / 100)}</b>
			{#if total}<span class="text-[13px] text-muted-foreground">{t('progress.of', { a: bytes(done), b: bytes(total) })}</span>{/if}
		</div>
		<Progress value={pct} max={100} aria-label={copying ? t('progress.copyTitle') : t('progress.title')} />

		<p class="mt-5 text-[13px] leading-[18px] text-muted-foreground" aria-live="polite">
			{#if app.finishing}
				{t('progress.finishing')}
			{:else}
				{t(phaseKey)}
				{#if path}
					<b class="block truncate text-sm leading-5 font-medium text-foreground" title={p?.path}>{base(path)}</b>
					{where}
				{/if}
			{/if}
		</p>

		<Figures rows={figures} />

		{#snippet actions()}
			{#if app.stopping}
				<Button variant="outline" size="lg" disabled>{t('progress.stopping')}</Button>
				<p class="text-[13px] leading-[18px] text-muted-foreground">{t('progress.stoppingHelp')}</p>
			{:else}
				<Button variant="outline" size="lg" disabled={app.finishing} onclick={() => app.stop()}>
					<Square class="size-3.5" />{t('progress.stop')}
				</Button>
				<p class="text-[13px] leading-[18px] text-muted-foreground">{t('progress.stopHelp')}</p>
			{/if}
		{/snippet}
	</Side>
</Frame>
