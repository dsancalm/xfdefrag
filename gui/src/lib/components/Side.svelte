<script lang="ts">
	// The task column (352 px) with its main action at the bottom.
	import type { Snippet } from 'svelte';
	let { children, actions, class: cls = '' }: { children: Snippet; actions?: Snippet; class?: string } = $props();
</script>

<aside class="flex min-h-0 flex-col overflow-y-auto border-l bg-card p-6 {cls}">
	{@render children()}
	{#if actions}
		<div class="mt-auto flex flex-col gap-2 pt-4">{@render actions()}</div>
	{/if}
</aside>
