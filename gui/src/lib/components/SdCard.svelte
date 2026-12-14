<script lang="ts">
	// SD card, drawn with Lucide's stroke (the design's own icon).
	let { size = 24, class: cls = '' }: { size?: number; class?: string } = $props();
</script>

<svg class={cls} width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
	<path d="M8 2h7l4 4v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V5Z" /><path d="M9 6v3" /><path d="M12 6v3" /><path d="M15 6v3" />
</svg>
