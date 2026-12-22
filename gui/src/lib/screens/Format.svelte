<script lang="ts">
	import TriangleAlert from '@lucide/svelte/icons/triangle-alert';
	import { RadioGroup } from 'bits-ui';
	import * as AlertDialog from '$lib/components/ui/alert-dialog';
	import { Button, buttonVariants } from '$lib/components/ui/button';
	import * as Select from '$lib/components/ui/select';
	import { Progress } from '$lib/components/ui/progress';
	import Frame from '$lib/components/Frame.svelte';
	import TopBar from '$lib/components/TopBar.svelte';
	import Side from '$lib/components/Side.svelte';
	import ErrorAlert from '$lib/components/ErrorAlert.svelte';
	import { cn } from '$lib/utils';
	import { app, labelOk, releasedNote, type FormatFs } from '$lib/app.svelte';
	import type { FormatSize } from '$lib/api';
	import { t, bytes, blockSize, percent } from '$lib/i18n/index.svelte';

	const name = $derived(app.driveName);
	const sizes = $derived(app.formatSizes[app.formatFs]?.sizes ?? []);
	const ready = $derived(sizes.length > 0);
	const fits = (fs: FormatFs) => app.formatSizes[fs]?.default != null;
	const okLabel = $derived(labelOk(app.formatFs, app.formatLabel));
	const chosen = $derived(sizes.find((s) => s.unit === app.formatUnit && s.ok));
	const pct = $derived(app.formatTotal ? app.formatDone / app.formatTotal : 0);
	const mountNote = $derived(releasedNote(app.released));
	const back = $derived(app.analysis ? 'top.analysis' : 'top.drives');

	function why(s: FormatSize) {
		if (s.reason === 'unit') return app.formatFs === 'FAT32' && s.unit > 65536 ? t('format.why.fat32') : t('format.why.sector');
		return s.reason === 'too_big' ? t('format.why.tooBig') : t('format.why.tooSmall');
	}
	const best = $derived(app.formatSizes[app.formatFs]?.default);
	const unitText = (u: number) => blockSize(u) + (u === best ? ` (${t('format.recommended')})` : '');
	const fsButton = cn(
		buttonVariants({ variant: 'outline' }),
		'h-auto flex-col items-start justify-start gap-0.5 px-3 py-2 text-left'
	);
</script>

<Frame>
	{#snippet top()}
		<TopBar
			back={back}
			onback={() => (app.analysis ? (app.screen = 'analysis') : app.backToDrives())}
			backDisabled={app.busy}
		/>
	{/snippet}

	<section class="enter max-w-[620px] overflow-y-auto px-12 pt-6 pb-10">
		<span class="inline-flex items-center gap-2 rounded-full bg-warning py-1 pr-2.5 pl-2 text-[13px] font-medium text-warning-foreground">
			<TriangleAlert class="size-3.5" />{t('format.badge')}
		</span>
		<h1 class="mt-3.5 text-display font-semibold wrap-anywhere">{t('format.headline', { a: name })}</h1>
		<p class="mt-3 text-base leading-6 text-muted-foreground">{t('format.p1')}</p>

		<h2 class="mt-7 mb-2 text-sm font-semibold">{t('format.which')}</h2>
		<ul>
			<li class="border-t py-2.5">
				<b class="block font-medium">exFAT</b>
				<span class="text-[13px] leading-[18px] text-muted-foreground">{t('format.exfat')}</span>
			</li>
			<li class="border-t py-2.5">
				<b class="block font-medium">FAT32</b>
				<span class="text-[13px] leading-[18px] text-muted-foreground">{t('format.fat32')}</span>
			</li>
			<li class="border-t py-2.5">
				<b class="block font-medium">{t('format.clusterTitle')}</b>
				<span class="text-[13px] leading-[18px] text-muted-foreground">{t('format.cluster')}</span>
			</li>
		</ul>
	</section>

	<Side>
		<h2 class="text-title font-semibold">{t('format.title')}</h2>
		<p class="mt-1 text-muted-foreground">{app.formatHalf ? t('format.half') : app.formatting ? t('format.progressLead') : ready || app.formatProblem ? t('format.lead') : t('format.reading')}</p>

		{#if app.formatProblem}
			<div class="mt-4"><ErrorAlert title={t('format.error')} problem={app.formatProblem} details={app.formatProblem.message} /></div>
			<!-- after one that failed half-way, only formatting again helps -->
			{#if mountNote && !app.formatHalf}<p class="mt-3 text-muted-foreground">{mountNote}</p>{/if}
		{/if}

		{#if ready}
			<div class="mt-5 flex flex-col gap-4">
				<div class="flex flex-col gap-1.5">
					<span id="fs-label" class="font-medium">{t('format.fs')}</span>
					<RadioGroup.Root
						class="relative grid grid-cols-2 gap-2"
						aria-labelledby="fs-label"
						orientation="horizontal"
						value={app.formatFs}
						onValueChange={(v) => app.setFormatFs(v as FormatFs)}
						disabled={app.formatting}
					>
						{#each ['exFAT', 'FAT32'] as const as fs (fs)}
							<RadioGroup.Item value={fs} class={fsButton} disabled={!fits(fs)}>
								<b class="font-semibold">{fs}</b>
								<small class="text-xs font-normal whitespace-normal text-muted-foreground">
									{fits(fs) ? (fs === 'exFAT' ? t('format.exfatShort') : t('format.fat32Short')) : t('format.noFit')}
								</small>
							</RadioGroup.Item>
						{/each}
						<!-- the mark of the chosen one slides from one to the other -->
						<span
							class="pointer-events-none absolute inset-y-0 left-0 w-[calc(50%-4px)] rounded-md border-2 border-primary transition-transform duration-300 ease-settle {app.formatFs === 'FAT32' ? 'translate-x-[calc(100%+8px)]' : ''}"
							aria-hidden="true"
						></span>
					</RadioGroup.Root>
				</div>

				<div class="flex flex-col gap-1.5">
					<span id="unit-label" class="font-medium">{t('format.unit')}</span>
					<Select.Root
						type="single"
						value={String(app.formatUnit)}
						onValueChange={(v) => (app.formatUnit = Number(v))}
						disabled={app.formatting}
					>
						<Select.Trigger aria-labelledby="unit-label">
							<span class="truncate">{unitText(app.formatUnit)}</span>
						</Select.Trigger>
						<Select.Content class="max-h-80">
							{#each sizes as s (s.unit)}
								<Select.Item value={String(s.unit)} label={unitText(s.unit)} disabled={!s.ok}>
									<span class="flex flex-col">
										<span>{unitText(s.unit)}</span>
										{#if !s.ok}<small class="text-xs text-muted-foreground">{why(s)}</small>{/if}
									</span>
								</Select.Item>
							{/each}
						</Select.Content>
					</Select.Root>
				</div>

				<div class="flex flex-col gap-1.5">
					<label for="fmt-label" class="font-medium">{t('format.label')}</label>
					<input
						id="fmt-label"
						class="h-9 rounded-md border border-input bg-background px-3 aria-invalid:border-destructive"
						bind:value={app.formatLabel}
						maxlength={11}
						spellcheck="false"
						autocomplete="off"
						disabled={app.formatting}
						aria-invalid={!okLabel}
						aria-describedby="fmt-label-help"
					/>
					<small id="fmt-label-help" class="text-xs {okLabel ? 'text-muted-foreground' : 'text-destructive'}">
						{app.formatFs === 'FAT32' ? t('format.labelFat32') : t('format.labelExfat')}
					</small>
				</div>
			</div>
		{/if}

		{#if app.formatting}
			<div class="mt-5 flex flex-col gap-2">
				<Progress value={pct * 100} max={100} aria-label={t('format.going')} />
				<p class="text-[13px] text-muted-foreground">{t('format.progress', { a: percent(pct) })}</p>
			</div>
		{/if}

		{#snippet actions()}
			{#if app.formatting}
				<p class="mb-2 text-[13px] leading-[18px] text-muted-foreground">
					<b class="font-medium text-foreground">{t('plan.unplug')}</b> {t('plan.unplugRest')}
				</p>
			{/if}
			<Button
				size="lg"
				variant="destructive"
				disabled={!ready || !chosen || !okLabel || app.busy}
				onclick={() => (app.formatAsk = true)}
			>
				{app.formatting ? t('format.going') : t('format.go')}
			</Button>
		{/snippet}
	</Side>
</Frame>

<AlertDialog.Root bind:open={app.formatAsk}>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title class="wrap-anywhere">{t('format.askTitle', { a: name })}</AlertDialog.Title>
			<AlertDialog.Description>
				<span class="mb-2 block font-mono wrap-anywhere text-foreground">
					{app.drive?.device} · {bytes(app.drive?.size || app.formatSizes[app.formatFs]?.volume_bytes || 0)}{app.fs ? ` · ${app.fs}` : ''}
				</span>
				{t('format.askBody', { a: app.formatFs, b: blockSize(app.formatUnit) })}
			</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer>
			<AlertDialog.Cancel>{t('format.askKeep')}</AlertDialog.Cancel>
			<AlertDialog.Action variant="destructive" onclick={() => app.format()}>
				{t('format.askGo')}
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
