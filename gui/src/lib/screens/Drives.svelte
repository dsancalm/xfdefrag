<script lang="ts">
	import { onMount } from 'svelte';
	import Usb from '@lucide/svelte/icons/usb';
	import HardDrive from '@lucide/svelte/icons/hard-drive';
	import ChevronRight from '@lucide/svelte/icons/chevron-right';
	import RefreshCw from '@lucide/svelte/icons/refresh-cw';
	import Disc3 from '@lucide/svelte/icons/disc-3';
	import Info from '@lucide/svelte/icons/info';
	import { Button } from '$lib/components/ui/button';
	import { Switch } from '$lib/components/ui/switch';
	import ClusterMap from '$lib/components/ClusterMap.svelte';
	import SdCard from '$lib/components/SdCard.svelte';
	import GithubMark from '$lib/components/GithubMark.svelte';
	import Licenses from '$lib/components/Licenses.svelte';
	import ErrorAlert from '$lib/components/ErrorAlert.svelte';
	import { flip } from 'svelte/animate';
	import Side from '$lib/components/Side.svelte';
	import { prefersReducedMotion } from 'svelte/motion';
	import { glide } from '$lib/motion';
	import { app } from '$lib/app.svelte';
	import { t, bytes } from '$lib/i18n/index.svelte';
	import { openRepo, type Drive } from '$lib/api';

	onMount(() => app.watchDrives());

	const isSd = (d: Drive) => /mmcblk|sdcard|sd[-_ ]?card/i.test(d.device + ' ' + d.label);
	// FAT12/16: the engine refuses them ("old_fat") but formats them. Only
	// udisks2 (Linux) tells them apart before a check; on macOS the check says so.
	const isOld = (d: Drive) => d.fs === 'FAT12' || d.fs === 'FAT16';

	// The two small maps of "what XFDefrag does": an illustration, the same
	// on every computer (32 × 4 cells, fixed seed), not data of a drive.
	function illustration() {
		let s = 11;
		const r = () => ((s = (s * 1664525 + 1013904223) >>> 0) / 4294967296);
		const before = new Uint8Array(128);
		let i = 0;
		while (i < 128) {
			const p = r();
			const [cls, len] = p < 0.56 ? [1, 3 + Math.floor(r() * 14)] : p < 0.76 ? [0, 1 + Math.floor(r() * 4)] : [2, 2 + Math.floor(r() * 6)];
			for (let k = 0; k < len && i < 128; k++) before[i++] = cls;
		}
		const after = new Uint8Array(128);
		after.fill(1, 0, before.filter((v) => v !== 0).length);
		return { before, after };
	}
	const demo = illustration();
	// The second map starts in pieces and gathers them, once, a moment after the
	// screen comes in.
	let after = $state.raw(prefersReducedMotion.current ? demo.after : demo.before);
	onMount(() => {
		const id = setTimeout(() => (after = demo.after), 900);
		return () => clearTimeout(id);
	});
</script>

<div class="grid h-full grid-cols-[minmax(0,1fr)_364px]">
	<main class="flex min-h-0 flex-col overflow-y-auto pt-9 pr-8 pb-6 pl-10">
		<div class="mb-5 flex items-end justify-between gap-4">
			<div>
				<h1 class="text-display font-semibold">{t('drives.title')}</h1>
				<p class="mt-1 text-muted-foreground">{t('drives.lead')}</p>
			</div>
			<!-- in steps: a smooth turn costs three times the CPU, and this one never ends -->
			<p class="flex shrink-0 items-center gap-1.5 text-[13px] text-muted-foreground">
				<RefreshCw class="size-3.5 animate-[spin_3s_steps(24)_infinite]" />{t('drives.scanning')}
			</p>
		</div>

		<!-- for screen readers: the list changes without anyone asking -->
		<p class="sr-only" aria-live="polite">
			{#if !app.drivesLoading && !app.drivesProblem}{app.drives.map((d) => d.label || t('drives.noName')).join(', ') || t('drives.empty.title')}{/if}
		</p>

		{#if app.notMounted && !app.drivesLoading}
			{@const { name, problem } = app.notMounted}
			<div class="mb-4"><ErrorAlert title={t('drives.notMountedAgain', { a: name })} {problem} details={problem.message} /></div>
		{/if}

		{#if app.drives.length}
			<ul class="flex flex-col gap-2">
				{#each app.drives as d, i (d.device)}
					<li animate:flip={glide()} class="animate-rise" style:animation-delay="{Math.min(i, 8) * 45}ms">
						<button
							class="group grid w-full grid-cols-[44px_minmax(0,1fr)_auto_16px] items-center gap-x-4 rounded-xl bg-card py-3 pr-4 pl-3 text-left shadow-panel transition duration-200 ease-settle active:scale-[0.99] active:duration-75"
							onclick={() => app.choose(d)}
						>
							<span class="row-span-2 grid size-11 place-items-center rounded-lg bg-muted text-muted-foreground transition-colors duration-200 group-hover:bg-primary group-hover:text-primary-foreground">
								{#if isSd(d)}<SdCard />{:else if d.removable}<Usb class="size-6" strokeWidth={1.5} />{:else}<HardDrive class="size-6" strokeWidth={1.5} />{/if}
							</span>
							<b class="truncate text-base leading-6 font-semibold">{d.label || t('drives.noName')}</b>
							<span class="col-start-3 row-span-2 row-start-1 max-w-40 truncate font-mono text-[13px] text-muted-foreground" title={d.device}>{d.device}</span>
							<ChevronRight class="col-start-4 row-span-2 row-start-1 size-4 text-muted-foreground transition-transform duration-200 ease-settle group-hover:translate-x-0.5" />
							<span class="col-start-2 grid min-w-0 grid-cols-[44px_56px_minmax(0,1fr)] gap-x-3 text-[13px] text-muted-foreground">
								<span>{d.fs}</span><span>{bytes(d.size)}</span>
								{#if isOld(d)}<span class="truncate" title={t('err.old_fat')}>{t('drives.oldFat')}</span>
								{:else}<span class="truncate" title={d.mounted_at}>{d.mounted_at ? t('drives.mountedAt', { a: d.mounted_at }) : t('drives.notMounted')}</span>{/if}
							</span>
						</button>
					</li>
				{/each}
			</ul>
		{:else if app.drivesLoading}
			<div class="py-10 text-muted-foreground">{t('drives.loading')}</div>
		{:else if app.drivesProblem?.code === 'no_udisks'}
			<div class="animate-rise pt-10 pb-11 text-muted-foreground">
				<HardDrive class="size-8" strokeWidth={1.5} />
				<h2 class="mt-3.5 mb-1.5 text-base leading-6 font-semibold text-foreground">{t('drives.noUdisks.title')}</h2>
				<p class="max-w-[460px]">{t('drives.noUdisks.body')}</p>
			</div>
		{:else if app.drivesProblem}
			<ErrorAlert title={t('drives.error')} problem={app.drivesProblem} details={app.drivesProblem.message} />
		{:else}
			<div class="animate-rise pt-10 pb-11 text-muted-foreground">
				<Usb class="size-8" strokeWidth={1.5} />
				<h2 class="mt-3.5 mb-1.5 text-base leading-6 font-semibold text-foreground">{t('drives.empty.title')}</h2>
				<p class="max-w-[460px]">{t('drives.empty.body')}</p>
			</div>
		{/if}

		<div class="mt-4 flex items-center justify-between">
			<Button variant="ghost" size="sm" class="-ml-3" onclick={() => app.openImage()}>
				<Disc3 />{t('drives.openImage')}
			</Button>
			<label class="inline-flex items-center gap-2.5 text-[13px] text-muted-foreground">
				<Switch checked={app.showAll} disabled={app.drivesLoading} onCheckedChange={(v) => app.toggleAll(v)} />
				{t('drives.showAll')}
			</label>
		</div>

		<p class="mt-auto flex items-center gap-2 pt-6 text-[13px] text-muted-foreground">
			<Info class="size-3.5 shrink-0" />
			<span class="text-balance">{t('drives.password')}</span>
			<span class="ml-auto text-xs whitespace-nowrap">XFDefrag {app.version}</span>
			<Licenses />
			<Button variant="ghost" size="icon" class="-my-2 -mr-2.5 size-8" title={t('drives.github')} aria-label={t('drives.github')} onclick={() => openRepo()}>
				<GithubMark />
			</Button>
		</p>
	</main>

	<Side>
		<h2 class="text-title font-semibold">{t('about.title')}</h2>
		<p class="mt-2 text-muted-foreground">{t('about.p1')}</p>
		<div class="mt-5 text-xs leading-4 text-muted-foreground">
			<span class="mb-1.5 block">{t('about.before')}</span>
			<div class="rounded-lg bg-map-well p-2"><ClusterMap cells={demo.before} from={demo.before} cols={32} label={t('about.before')} /></div>
			<span class="mt-3 mb-1.5 block">{t('about.after')}</span>
			<div class="rounded-lg bg-map-well p-2"><ClusterMap cells={after} from={demo.before} cols={32} label={t('about.after')} /></div>
		</div>
		<p class="mt-5 text-muted-foreground">{t('about.p2')}</p>
		<p class="mt-3 text-muted-foreground"><b class="font-medium text-foreground">{t('about.backup')}</b> {t('about.backupRest')}</p>
	</Side>
</div>
