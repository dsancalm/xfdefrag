<script lang="ts">
	import { drawSwatch, type Swatch } from '$lib/map';
	import { theme } from '$lib/theme.svelte';
	import { t, type Key } from '$lib/i18n/index.svelte';

	let { items }: { items: { cls: Swatch; key: Key }[] } = $props();

	function swatch(node: HTMLCanvasElement, cls: Swatch) {
		$effect(() => {
			void theme.dark;
			drawSwatch(node, cls);
		});
	}
</script>

<div class="mt-2.5 flex flex-wrap gap-x-5 gap-y-1.5 text-xs text-muted-foreground">
	{#each items as it (it.key)}
		<span class="inline-flex items-center gap-1.5">
			<canvas class="size-2.5" use:swatch={it.cls} aria-hidden="true"></canvas>{t(it.key)}
		</span>
	{/each}
</div>
