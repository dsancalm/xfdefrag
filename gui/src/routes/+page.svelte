<script lang="ts">
	import { onMount } from 'svelte';
	import * as AlertDialog from '$lib/components/ui/alert-dialog';
	import { buttonVariants } from '$lib/components/ui/button';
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
	<AlertDialog.Content class="max-w-sm! gap-3 rounded-lg p-6">
		<AlertDialog.Header>
			<AlertDialog.Title class="text-base font-semibold">{t('close.title')}</AlertDialog.Title>
			<AlertDialog.Description class="text-[13px] leading-[18px] text-muted-foreground">{t('close.body')}</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer class="mx-0 mt-2 mb-0 gap-2 border-0 bg-transparent p-0">
			<AlertDialog.Cancel class={buttonVariants({ variant: 'outline' })} disabled={app.closing}>{t('close.keep')}</AlertDialog.Cancel>
			<AlertDialog.Action
				class={buttonVariants({ variant: 'default' })}
				disabled={app.closing}
				onclick={() => app.stopAndClose()}
			>
				{app.closing ? t('close.waiting') : t('close.stop')}
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
