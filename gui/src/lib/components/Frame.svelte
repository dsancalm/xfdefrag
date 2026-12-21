<script lang="ts">
	// The window of every screen after the drive list: top bar and map on the
	// left, task panel on the right (the map never moves between screens).
	import type { Snippet } from 'svelte';
	let { top, children }: { top: Snippet; children: Snippet } = $props();
</script>

<div class="grid h-full grid-cols-[minmax(0,1fr)_364px] grid-rows-[60px_minmax(0,1fr)] [&>aside]:col-start-2 [&>aside]:row-span-2 [&>aside]:row-start-1">
	{@render top()}
	{@render children()}
</div>
