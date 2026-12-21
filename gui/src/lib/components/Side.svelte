<script lang="ts">
	// The task panel, floating over the window. What it says scrolls; its
	// actions stay at the bottom, always in view.
	import type { Snippet } from 'svelte';
	let { children, actions }: { children: Snippet; actions?: Snippet } = $props();

	let room = $state(0);
	let text = $state(0);
</script>

<aside class="my-3 mr-3 flex min-h-0 flex-col overflow-hidden rounded-xl bg-card shadow-panel">
	<!-- focusable when it scrolls, so that the keyboard can do it (WebKit does not focus scroll areas on its own) -->
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<div class="min-h-0 flex-1 overflow-y-auto overscroll-contain -outline-offset-2!" bind:clientHeight={room} tabindex={text > room ? 0 : undefined}>
		<div class="enter flex flex-col p-6" bind:offsetHeight={text}>{@render children()}</div>
	</div>
	{#if actions}
		<div class="flex flex-col gap-2 border-t px-6 pt-4 pb-6">{@render actions()}</div>
	{/if}
</aside>
