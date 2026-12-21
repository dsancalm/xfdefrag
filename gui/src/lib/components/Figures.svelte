<script lang="ts">
	// A short table of figures: a label and its value, and the value before
	// when `columns` names the two.
	interface Row {
		label: string;
		value: string;
		was?: string;
	}
	let { rows, columns }: { rows: Row[]; columns?: [string, string] } = $props();
	const head = 'pb-1.5 pl-3 text-right text-xs font-normal text-muted-foreground';
</script>

<table class="mt-5 w-full border-collapse">
	{#if columns}
		<thead>
			<tr><td></td>{#each columns as c (c)}<th scope="col" class={head}>{c}</th>{/each}</tr>
		</thead>
	{/if}
	<tbody>
		{#each rows as r (r.label)}
			<tr class="not-first:border-t">
				<th scope="row" class="py-2 text-left text-[13px] font-normal text-muted-foreground">{r.label}</th>
				{#if columns}<td class="py-2 pl-3 text-right whitespace-nowrap text-muted-foreground">{r.was}</td>{/if}
				<td class="py-2 pl-3 text-right font-medium whitespace-nowrap">{r.value}</td>
			</tr>
		{/each}
	</tbody>
</table>
