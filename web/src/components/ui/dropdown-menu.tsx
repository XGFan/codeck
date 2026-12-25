import { Check, ChevronRight } from "lucide-react";
import { DropdownMenu as DropdownMenuPrimitive } from "radix-ui";
import type { ComponentProps } from "react";
import { cn } from "@/lib/cn";

export const DropdownMenu = DropdownMenuPrimitive.Root;
export const DropdownMenuTrigger = DropdownMenuPrimitive.Trigger;

export function DropdownMenuContent({
  className,
  sideOffset = 4,
  ...props
}: ComponentProps<typeof DropdownMenuPrimitive.Content>) {
  return (
    <DropdownMenuPrimitive.Portal>
      <DropdownMenuPrimitive.Content
        sideOffset={sideOffset}
        className={cn("fade-in z-50 min-w-36 rounded-xl bg-ground p-[5px] shadow-float", className)}
        {...props}
      />
    </DropdownMenuPrimitive.Portal>
  );
}

export function DropdownMenuItem({ className, ...props }: ComponentProps<typeof DropdownMenuPrimitive.Item>) {
  return (
    <DropdownMenuPrimitive.Item
      className={cn(
        "flex cursor-default min-h-[28px] items-center gap-2 rounded-md px-2 py-1 text-[13px] outline-none data-[highlighted]:bg-selection",
        className,
      )}
      {...props}
    />
  );
}

/** A menu item with an on / off state (role menuitemcheckbox); a check mark shows it on. */
export function DropdownMenuCheckboxItem({
  className,
  children,
  ...props
}: ComponentProps<typeof DropdownMenuPrimitive.CheckboxItem>) {
  return (
    <DropdownMenuPrimitive.CheckboxItem
      className={cn(
        "flex cursor-default min-h-[28px] items-center gap-2 rounded-md px-2 py-1 text-[13px] outline-none data-[highlighted]:bg-selection",
        className,
      )}
      {...props}
    >
      <span className="flex size-[13px] items-center justify-center">
        <DropdownMenuPrimitive.ItemIndicator>
          <Check size={13} strokeWidth={1.8} aria-hidden />
        </DropdownMenuPrimitive.ItemIndicator>
      </span>
      {children}
    </DropdownMenuPrimitive.CheckboxItem>
  );
}

export const DropdownMenuSub = DropdownMenuPrimitive.Sub;

/** An item that opens a submenu (hover or →), with a value and an arrow at the right. */
export function DropdownMenuSubTrigger({
  className,
  children,
  ...props
}: ComponentProps<typeof DropdownMenuPrimitive.SubTrigger>) {
  return (
    <DropdownMenuPrimitive.SubTrigger
      className={cn(
        "flex cursor-default min-h-[28px] items-center gap-2 rounded-md px-2 py-1 text-[13px] outline-none data-[highlighted]:bg-selection data-[state=open]:bg-selection",
        className,
      )}
      {...props}
    >
      {children}
      <ChevronRight size={13} strokeWidth={1.8} className="ml-auto text-secondary" aria-hidden />
    </DropdownMenuPrimitive.SubTrigger>
  );
}

export function DropdownMenuSubContent({
  className,
  ...props
}: ComponentProps<typeof DropdownMenuPrimitive.SubContent>) {
  return (
    <DropdownMenuPrimitive.Portal>
      <DropdownMenuPrimitive.SubContent
        className={cn("fade-in z-50 min-w-36 rounded-xl bg-ground p-[5px] shadow-float", className)}
        {...props}
      />
    </DropdownMenuPrimitive.Portal>
  );
}

/** A small grey heading inside a menu. */
export function DropdownMenuLabel({ className, ...props }: ComponentProps<typeof DropdownMenuPrimitive.Label>) {
  return (
    <DropdownMenuPrimitive.Label className={cn("px-2 pt-1 pb-0.5 text-[12px] text-secondary", className)} {...props} />
  );
}

export function DropdownMenuSeparator({ className, ...props }: ComponentProps<typeof DropdownMenuPrimitive.Separator>) {
  return <DropdownMenuPrimitive.Separator className={cn("my-1 h-px bg-border", className)} {...props} />;
}
