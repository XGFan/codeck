import { Dialog as DialogPrimitive } from "radix-ui";
import type { ComponentProps } from "react";
import { cn } from "@/lib/cn";

export const Dialog = DialogPrimitive.Root;

export function DialogContent({ className, children, ...props }: ComponentProps<typeof DialogPrimitive.Content>) {
  return (
    <DialogPrimitive.Portal>
      <DialogPrimitive.Overlay className="fade-in fixed inset-0 z-50 bg-black/25" />
      <DialogPrimitive.Content
        className={cn(
          "fade-in fixed left-1/2 top-1/2 z-50 w-[480px] max-w-[90vw] -translate-x-1/2 -translate-y-1/2 rounded-2xl bg-ground p-5 shadow-dialog",
          className,
        )}
        {...props}
      >
        {children}
      </DialogPrimitive.Content>
    </DialogPrimitive.Portal>
  );
}

/**
 * A large panel over the window (⌘K search, stats): a lighter backdrop, rounded, a deeper shadow. Centered
 * horizontally; the caller places it vertically and sizes it.
 */
export function PanelDialogContent({
  className,
  overlayTestId,
  children,
  ...props
}: ComponentProps<typeof DialogPrimitive.Content> & { overlayTestId?: string }) {
  return (
    <DialogPrimitive.Portal>
      <DialogPrimitive.Overlay data-testid={overlayTestId} className="fade-in fixed inset-0 z-50 bg-black/20" />
      <DialogPrimitive.Content
        className={cn(
          "fade-in fixed left-1/2 z-50 -translate-x-1/2 overflow-hidden rounded-2xl text-text shadow-dialog",
          className,
        )}
        {...props}
      >
        {children}
      </DialogPrimitive.Content>
    </DialogPrimitive.Portal>
  );
}

export function DialogTitle({ className, ...props }: ComponentProps<typeof DialogPrimitive.Title>) {
  return <DialogPrimitive.Title className={cn("mb-3 text-[16px] font-semibold", className)} {...props} />;
}

export const DialogDescription = DialogPrimitive.Description;
