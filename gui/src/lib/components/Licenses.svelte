<script lang="ts">
	// The third-party notices: the licence texts of what the app carries
	// inside (gui/third-party.ts writes them at build time) and, in the
	// AppImage, of the system libraries next to it, loaded on open.
	import { Dialog } from 'bits-ui';
	import { Button } from '$lib/components/ui/button';
	import { t } from '$lib/i18n/index.svelte';
	import { systemNotices } from '$lib/api';
	import type { Group, ThirdParty } from 'virtual:third-party';

	let open = $state(false);
	let data = $state.raw<ThirdParty | null>(null);
	let system = $state.raw<Group[]>([]);

	async function load() {
		if (data) return;
		data = JSON.parse((await import('virtual:third-party')).default);
		system = await systemNotices();
	}
</script>

{#snippet list(groups: Group[], heading: 'h3' | 'h4')}
	{#each groups as g, i (i)}
		<section class={['[content-visibility:auto] [contain-intrinsic-size:auto_400px]', i && 'mt-5 border-t pt-4']}>
			<svelte:element this={heading} class="mb-2 font-semibold break-words text-foreground">{g.names.join(', ')}</svelte:element>
			<pre class="font-mono text-[11px] leading-4 whitespace-pre-wrap text-muted-foreground">{g.text}</pre>
		</section>
	{/each}
{/snippet}

<Dialog.Root bind:open onOpenChange={(v) => v && load()}>
	<Dialog.Trigger>
		{#snippet child({ props })}
			<Button {...props} variant="ghost" size="sm" class="-my-2 px-2 text-xs font-normal text-muted-foreground">{t('licenses.open')}</Button>
		{/snippet}
	</Dialog.Trigger>
	<Dialog.Portal>
		<Dialog.Overlay class="fixed inset-0 z-50 bg-black/10 supports-backdrop-filter:backdrop-blur-xs" />
		<Dialog.Content
			class="fixed top-1/2 left-1/2 z-50 flex max-h-[calc(100vh-64px)] w-[calc(100vw-64px)] max-w-2xl -translate-x-1/2 -translate-y-1/2 flex-col gap-3 rounded-lg bg-popover p-6 text-popover-foreground ring-1 ring-foreground/10"
		>
			<Dialog.Title class="text-base font-semibold">{t('licenses.title')}</Dialog.Title>
			<Dialog.Description class="text-[13px] leading-[18px] text-muted-foreground">{t('licenses.body')}</Dialog.Description>
			<!-- focusable so the keyboard can scroll it (WebKit does not focus scroll areas on its own) -->
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<div
				role="region"
				aria-label={t('licenses.title')}
				tabindex="0"
				class="selectable min-h-0 flex-1 overflow-y-auto rounded-md border bg-card p-4 text-xs leading-4 outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
			>
				{#if !data}
					<p class="text-muted-foreground">{t('licenses.loading')}</p>
				{:else if !data.groups.length}
					<p class="text-muted-foreground">{t('licenses.dev')}</p>
				{:else}
					{@render list(data.groups, 'h3')}
					{#if system.length}
						<h3 class="mt-8 mb-1 text-sm font-semibold text-foreground">{t('licenses.system')}</h3>
						<p class="mb-4 text-muted-foreground">{t('licenses.systemBody')}</p>
						{@render list(system, 'h4')}
					{/if}
				{/if}
			</div>
			<div class="flex justify-end">
				<Dialog.Close>
					{#snippet child({ props })}
						<Button {...props} variant="outline">{t('licenses.close')}</Button>
					{/snippet}
				</Dialog.Close>
			</div>
		</Dialog.Content>
	</Dialog.Portal>
</Dialog.Root>
