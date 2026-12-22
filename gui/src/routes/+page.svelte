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
	$effect(() => {
		void app.screen;
		void app.busy;
		tick().then(() => {
			const h1 = document.querySelector('h1');
			if (!h1 || document.activeElement !== document.body) return;
			h1.tabIndex = -1;
			h1.focus({ preventScroll: true });
		});
	});
</script>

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
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>{t('close.title')}</AlertDialog.Title>
			<AlertDialog.Description>{t('close.body')}</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer>
			<AlertDialog.Cancel disabled={app.closing}>{t('close.keep')}</AlertDialog.Cancel>
			<AlertDialog.Action disabled={app.closing} onclick={() => app.stopAndClose()}>
				{app.closing ? t('close.waiting') : t('close.stop')}
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
