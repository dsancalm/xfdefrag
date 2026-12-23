<script lang="ts">
	import { onMount, tick } from 'svelte';
	import * as AlertDialog from '$lib/components/ui/alert-dialog';
	import Drives from '$lib/screens/Drives.svelte';
	import Analysis from '$lib/screens/Analysis.svelte';
	import Plan from '$lib/screens/Plan.svelte';
	import Progress from '$lib/screens/Progress.svelte';
	import Result from '$lib/screens/Result.svelte';
	import Recover from '$lib/screens/Recover.svelte';
	import Copy from '$lib/screens/Copy.svelte';
	import Format from '$lib/screens/Format.svelte';
	import { app } from '$lib/app.svelte';
	import { followSystem } from '$lib/theme.svelte';
	import { t } from '$lib/i18n/index.svelte';

	onMount(() => {
		followSystem();
		app.init();
	});

	// The button that changed the screen goes away with it and the focus is lost:
	// it moves to the new heading, where Tab and screen readers carry on.
	// So does a row of the drive list that goes when its drive is unplugged.
	const listed = $derived(app.drives.map((d) => d.device).join());
	$effect(() => {
		void app.screen;
		void listed;
		void app.busy;
		void app.stopping;
		void app.copyQueue.length;
		tick().then(() => {
			// an error takes the place of the heading
			const h1 = document.querySelector('h1') ?? document.querySelector<HTMLElement>('[role=alert]');
			if (!h1 || document.activeElement !== document.body) return;
			h1.tabIndex = -1;
			h1.focus({ preventScroll: true });
		});
	});

	// Closing cuts a move, or waits for what cannot be left half-done.
	const repairing = $derived(app.screen === 'recover');
	const finishes = $derived(app.formatting || repairing);
	$effect(() => {
		if (!app.working && !app.closing) app.closeAsked = false;
	});

	// WebKit's own menu can reload the page, which loses sight of a run in
	// progress. It stays where it is for text: a field, or a selection.
	function oncontextmenu(e: MouseEvent) {
		const el = e.target as Element;
		if (!el.closest('input') && !(el.closest('.selectable') && String(getSelection()))) e.preventDefault();
	}
</script>

<svelte:window {oncontextmenu} />

{#if app.ready}
	{#if app.screen === 'drives'}<Drives />
	{:else if app.screen === 'analysis'}<Analysis />
	{:else if app.screen === 'plan'}<Plan />
	{:else if app.screen === 'progress'}<Progress />
	{:else if app.screen === 'result'}<Result />
	{:else if app.screen === 'recover'}<Recover />
	{:else if app.screen === 'copy'}<Copy />
	{:else if app.screen === 'format'}<Format />
	{/if}
{/if}

<AlertDialog.Root bind:open={app.closeAsked}>
	<AlertDialog.Content escapeKeydownBehavior={app.closing ? 'ignore' : 'close'}>
		<AlertDialog.Header>
			<AlertDialog.Title>{finishes ? t('close.finishTitle') : t('close.title')}</AlertDialog.Title>
			<AlertDialog.Description>
				{app.formatting
					? t('close.formatting')
					: repairing
						? t('close.repairing')
						: app.screen === 'progress' && !app.finishing
							? t('close.body')
							: t('close.reading')}
			</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer>
			<AlertDialog.Cancel disabled={app.closing}>{t('close.keep')}</AlertDialog.Cancel>
			<AlertDialog.Action disabled={app.closing} onclick={() => app.stopAndClose()}>
				{#if finishes}
					{app.closing ? t('close.finishing') : t('close.finish')}
				{:else}
					{app.closing ? t('close.waiting') : t('close.stop')}
				{/if}
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
