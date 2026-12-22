<script lang="ts">
	import TriangleAlert from '@lucide/svelte/icons/triangle-alert';
	import { Button } from '$lib/components/ui/button';
	import Frame from '$lib/components/Frame.svelte';
	import TopBar from '$lib/components/TopBar.svelte';
	import Side from '$lib/components/Side.svelte';
	import ErrorAlert from '$lib/components/ErrorAlert.svelte';
	import { app } from '$lib/app.svelte';
	import { t } from '$lib/i18n/index.svelte';

	// dirty, or a repair only the system's repair can finish (fsck)
	const dirty = $derived(app.recoverKind !== 'interrupted');
	const fsck = $derived(app.recoverKind === 'fsck');
	const dev = $derived(app.drive?.device ?? '');
	const exfat = $derived(app.fs === 'exFAT');
	const step = 'grid grid-cols-[28px_1fr] gap-3 border-t py-2.5';
	const num =
		'grid size-6 place-items-center rounded-full border border-input text-xs font-semibold text-muted-foreground';
</script>

<Frame>
	{#snippet top()}
		<TopBar back="top.drives" onback={() => app.backToDrives()} backDisabled={app.busy} />
	{/snippet}

	<section class="max-w-[620px] overflow-y-auto px-12 py-10">
		<span class="inline-flex items-center gap-2 rounded-full bg-warning py-1 pr-2.5 pl-2 text-[13px] font-medium text-warning-foreground">
			<TriangleAlert class="size-3.5" />{dirty && !fsck ? t('dirty.badge') : t('recover.badge')}
		</span>
		<h1 class="mt-3.5 text-2xl leading-8 font-semibold">{dirty && !fsck ? t('dirty.headline') : t('recover.headline')}</h1>
		<p class="mt-3 text-base leading-6 text-muted-foreground">
			{fsck ? t('fsck.p1') : dirty ? t('dirty.p1') : t('recover.p1')}
			{#if !dirty && app.recoverClean}{' '}{t('recover.clean')}{/if}
		</p>
		<p class="mt-3 text-base leading-6 text-muted-foreground">
			<b class="font-semibold text-foreground">{dirty ? t('dirty.p2strong') : t('recover.p2strong')}</b>
			{dirty ? t('dirty.p2') : t('recover.p2')}
		</p>

		<h2 class="mt-7 mb-2 text-sm font-semibold">{dirty ? t('dirty.how') : t('recover.what')}</h2>
		{#if dirty}
			<ul class="mt-3">
				<li class="border-t py-2.5">
					<b class="block font-medium">{t('dirty.linux')}</b>
					<span class="text-[13px] leading-[18px] text-muted-foreground">
						{t('dirty.linuxHow')}
						<span class="selectable font-mono">sudo {exfat ? 'fsck.exfat' : 'fsck.vfat'} {dev}</span>
						{#if !app.fs}{t('dirty.linuxOr', { a: 'fsck.exfat' })}{/if}
					</span>
				</li>
				<li class="border-t py-2.5">
					<b class="block font-medium">{t('dirty.mac')}</b>
					<span class="text-[13px] leading-[18px] text-muted-foreground">{t('dirty.macHow')}</span>
				</li>
			</ul>
		{:else}
			<ol class="mt-3">
				<li class={step}><span class={num}>1</span><div><b class="block font-medium">{t('recover.s1')}</b><span class="text-[13px] leading-[18px] text-muted-foreground">{t('recover.s1b')}</span></div></li>
				<li class={step}><span class={num}>2</span><div><b class="block font-medium">{t('recover.s2')}</b></div></li>
				<li class={step}><span class={num}>3</span><div><b class="block font-medium">{t('recover.s3')}</b><span class="text-[13px] leading-[18px] text-muted-foreground">{t('recover.s3b')}</span></div></li>
			</ol>
		{/if}
	</section>

	<Side>
		{#if app.problem && (!dirty || fsck)}
			<ErrorAlert title={t('recover.failed')} problem={app.problem} details={app.details} />
		{:else}
			<h2 class="text-xl leading-7 font-semibold">{dirty ? t('dirty.title') : t('recover.title')}</h2>
			<p class="mt-1 text-muted-foreground">{dirty ? t('dirty.lead') : t('recover.lead')}</p>
		{/if}
		{#if app.copyCut}<p class="mt-3 text-muted-foreground">{t('copy.cut', { a: app.copyCut.done, b: app.copyCut.of })}</p>{/if}
		{#snippet actions()}
			{#if dirty}
				<Button size="lg" onclick={() => app.analyze()}>{t('top.reanalyze')}</Button>
			{:else}
				<Button size="lg" disabled={app.busy} onclick={() => app.recover()}>
					{app.busy ? t('recover.going') : app.problem ? t('error.retry') : t('recover.go')}
				</Button>
			{/if}
		{/snippet}
	</Side>
</Frame>
