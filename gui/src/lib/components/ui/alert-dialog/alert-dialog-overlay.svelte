<script lang="ts">
	import { AlertDialog as AlertDialogPrimitive } from "bits-ui";
	import { veil } from "$lib/motion";
	import { cn } from "$lib/utils.js";

	let {
		ref = $bindable(null),
		class: className,
		...restProps
	}: AlertDialogPrimitive.OverlayProps = $props();
</script>

<AlertDialogPrimitive.Overlay
	bind:ref
	data-slot="alert-dialog-overlay"
	class={cn(veil, className)}
	{...restProps}
/>
