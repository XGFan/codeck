import type { ComponentProps } from "react";
import { cn } from "@/lib/cn";

export function Input({ className, ...props }: ComponentProps<"input">) {
  return (
    <input
      className={cn(
        "h-7 w-full rounded-md border border-control-border bg-ground px-2 text-[13px] placeholder:text-secondary focus-ring",
        className,
      )}
      {...props}
    />
  );
}
