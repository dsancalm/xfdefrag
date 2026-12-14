<script lang="ts">
	import TriangleAlert from '@lucide/svelte/icons/triangle-alert';
	import * as Alert from '$lib/components/ui/alert';
	import type { Problem } from '$lib/api';
	import { t, type Key } from '$lib/i18n/index.svelte';
	import { app } from '$lib/app.svelte';

	let { title, problem, details = '' }: { title: string; problem: Problem; details?: string } = $props();

	const name = $derived(app.drive?.label || app.drive?.device || '');
	const text = $derived.by(() => {
		const key = `err.${problem.code}` as Key;
		const s = t(key, { a: name });
		return s === key ? problem.message || t('err.error') : s;
	});
</script>

<Alert.Root variant="destructive">
	<TriangleAlert />
	<Alert.Title>{title}</Alert.Title>
	<Alert.Description>
		<p>{text}</p>
		{#if details && details !== text}
			<details class="mt-2 text-muted-foreground">
				<summary class="cursor-pointer">{t('error.details')}</summary>
				<pre class="selectable mt-1 max-h-40 overflow-auto font-mono text-xs whitespace-pre-wrap">{details}</pre>
			</details>
		{/if}
	</Alert.Description>
</Alert.Root>
