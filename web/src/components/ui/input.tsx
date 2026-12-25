import type { ComponentProps } from "react";
import { cn } from "@/lib/cn";

export function Input({ className, ...props }: ComponentProps<"input">) {
  return (
    <input
      className={cn(
        "h-7 w-full rounded-md border border-border bg-ground px-2 text-[13px] placeholder:text-secondary focus-ring",
        className,
      )}
      {...props}
    />
  );
}

type DialogSearchBarProps = ({ as?: "div" } & ComponentProps<"div">) | ({ as: "label" } & ComponentProps<"label">);

/**
 * Shared search/filter bar container for dialogs: draws an inset focus ring via `focus-ring-within-inset` so
 * `overflow-hidden` modal panels never clip the top or side focus edges.
 */
export function DialogSearchBar({ as = "div", className, ...props }: DialogSearchBarProps) {
  const cls = cn("flex items-center focus-ring-within-inset", className);
  if (as === "label") return <label className={cls} {...(props as ComponentProps<"label">)} />;
  return <div className={cls} {...(props as ComponentProps<"div">)} />;
}
