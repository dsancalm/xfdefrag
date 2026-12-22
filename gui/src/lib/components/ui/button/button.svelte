<script lang="ts" module>
	import { type VariantProps, tv } from "tailwind-variants";
	import { cn, type WithElementRef } from "$lib/utils.js";
	import type { HTMLButtonAttributes } from "svelte/elements";

	// Sizes and shapes of the approved design (v1.1/diseno): h-9 default,
	// h-11 for the main action, h-8 small.
	export const buttonVariants = tv({
		base: "aria-invalid:ring-destructive/20 aria-invalid:border-destructive inline-flex shrink-0 items-center justify-center gap-2 whitespace-nowrap rounded-md border border-transparent text-sm font-medium transition duration-150 select-none active:scale-[0.98] active:brightness-90 active:duration-75 disabled:pointer-events-none disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
		variants: {
			variant: {
				default: "bg-primary text-primary-foreground shadow-key hover:brightness-110",
				outline: "border-input bg-background text-foreground hover:bg-accent",
				ghost: "text-foreground hover:bg-accent",
				destructive: "bg-destructive text-destructive-foreground shadow-key hover:brightness-110",
				link: "text-foreground h-auto! min-h-6 px-0! underline decoration-input underline-offset-3 hover:decoration-foreground",
			},
			size: {
				default: "h-9 px-4",
				sm: "h-8 gap-1.5 px-3",
				lg: "h-11 px-6 text-[15px]",
				icon: "size-9",
			},
		},
		defaultVariants: {
			variant: "default",
			size: "default",
		},
	});

	export type ButtonVariant = VariantProps<typeof buttonVariants>["variant"];
	export type ButtonSize = VariantProps<typeof buttonVariants>["size"];

	export type ButtonProps = WithElementRef<HTMLButtonAttributes> & {
		variant?: ButtonVariant;
		size?: ButtonSize;
	};
</script>

<script lang="ts">
	let {
		class: className,
		variant = "default",
		size = "default",
		ref = $bindable(null),
		type = "button",
		disabled,
		children,
		...restProps
	}: ButtonProps = $props();
</script>

<button
	bind:this={ref}
	data-slot="button"
	class={cn(buttonVariants({ variant, size }), className)}
	{type}
	{disabled}
	{...restProps}
>
	{@render children?.()}
</button>
