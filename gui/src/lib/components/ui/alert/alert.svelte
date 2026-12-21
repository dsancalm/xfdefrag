<script lang="ts" module>
	import { type VariantProps, tv } from "tailwind-variants";

	// Alerts of the design: warning (amber, no border) and error.
	export const alertVariants = tv({
		base: "relative grid w-full grid-cols-[0_1fr] items-start gap-y-0.5 rounded-lg border px-3.5 py-3 text-[13px] leading-[18px] has-[>svg]:grid-cols-[16px_1fr] has-[>svg]:gap-x-2.5 [&>svg]:size-4 [&>svg]:translate-y-px [&>svg]:text-current",
		variants: {
			variant: {
				default: "bg-card text-card-foreground",
				warning: "border-transparent bg-warning text-warning-foreground",
				destructive: "border-destructive/35 bg-[color-mix(in_oklch,var(--destructive)_6%,var(--card))] text-destructive *:data-[slot=alert-description]:text-foreground",
			},
		},
		defaultVariants: {
			variant: "default",
		},
	});

	export type AlertVariant = VariantProps<typeof alertVariants>["variant"];
</script>

<script lang="ts">
	import { cn, type WithElementRef } from "$lib/utils.js";
	import type { HTMLAttributes } from "svelte/elements";

	let {
		ref = $bindable(null),
		class: className,
		variant = "default",
		children,
		...restProps
	}: WithElementRef<HTMLAttributes<HTMLDivElement>> & {
		variant?: AlertVariant;
	} = $props();
</script>

<div
	bind:this={ref}
	data-slot="alert"
	role={variant === "default" ? "status" : "alert"}
	class={cn(alertVariants({ variant }), className)}
	{...restProps}
>
	{@render children?.()}
</div>
