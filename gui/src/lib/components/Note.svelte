<!-- SPDX-License-Identifier: MIT -->
<script lang="ts">
	// A line of small print with its icon.
	import type { Component, Snippet } from 'svelte';
	let { icon: Icon, tone = 'text-foreground', children }: { icon: Component<{ class?: string }>; tone?: string; children: Snippet } = $props();
</script>

<div class="grid grid-cols-[16px_1fr] gap-2.5 text-[13px] leading-[18px] text-muted-foreground">
	<Icon class="mt-px size-4 {tone}" />
	<span>{@render children()}</span>
</div>
