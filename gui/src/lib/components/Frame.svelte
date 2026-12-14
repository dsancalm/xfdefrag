<script lang="ts">
	// Top bar + map side + task column: the window of every screen after
	// the drive list (design: the map never moves between screens).
	import type { Snippet } from 'svelte';
	let { top, children }: { top: Snippet; children: Snippet } = $props();
</script>

<div class="grid h-full grid-rows-[52px_minmax(0,1fr)]">
	{@render top()}
	<div class="grid min-h-0 grid-cols-[minmax(0,1fr)_352px]">
		{@render children()}
	</div>
</div>
