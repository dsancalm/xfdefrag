<script lang="ts">
	// The third-party notices: the licence texts of what the app carries
	// inside (gui/third-party.ts writes them at build time), loaded on open.
	import { Dialog } from 'bits-ui';
	import { Button } from '$lib/components/ui/button';
	import { t } from '$lib/i18n/index.svelte';
	import type { ThirdParty } from 'virtual:third-party';

	let open = $state(false);
	let data = $state<ThirdParty | null>(null);

	async function load() {
		if (!data) data = JSON.parse((await import('virtual:third-party')).default);
	}
</script>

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
			<div class="selectable min-h-0 flex-1 overflow-y-auto rounded-md border bg-card p-4 text-xs leading-4">
				{#if !data}
					<p class="text-muted-foreground">{t('licenses.loading')}</p>
				{:else if !data.groups.length}
					<p class="text-muted-foreground">{t('licenses.dev')}</p>
				{:else}
					{#each data.groups as g, i (i)}
						<section class={i ? 'mt-5 border-t pt-4' : ''}>
							<h3 class="mb-2 font-semibold text-foreground">{g.names.join(', ')}</h3>
							<pre class="font-mono text-[11px] leading-4 whitespace-pre-wrap text-muted-foreground">{g.text}</pre>
						</section>
					{/each}
					{#if data.bare.length}
						<section class="mt-5 border-t pt-4">
							<h3 class="mb-2 font-semibold text-foreground">{t('licenses.bare')}</h3>
							<ul class="font-mono text-[11px] leading-4 text-muted-foreground">
								{#each data.bare as b (b)}<li>{b}</li>{/each}
							</ul>
						</section>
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
