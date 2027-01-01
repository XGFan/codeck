import { useRef, type ReactNode } from "react";
import { Dialog, DialogTitle, DrawerDialogContent } from "@/components/ui/dialog";

export interface ResponsiveDrawerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** When false, renders `children` inline without a Dialog wrapper. */
  narrow: boolean;
  /** Accessible dialog title (visually hidden via `sr-only`). */
  title: string;
  side?: "left" | "right";
  /** Full viewport width (`w-full min-w-0 max-w-full`) instead of side sheet (`w-[min(320px,85vw)] max-w-full`). */
  fullWidth?: boolean;
  /** Optional DOM id on the dialog content element (for `aria-controls`). */
  contentId?: string;
  /** Optional `data-testid` on the dialog content element. */
  testId?: string;
  /** Optional `data-testid` on the backdrop overlay. */
  overlayTestId?: string;
  /** Fallback element to focus on close if the original trigger was unmounted while the drawer was open. */
  fallbackFocus?: () => HTMLElement | null;
  className?: string;
  children: ReactNode;
}

interface ReturnFocus {
  el: HTMLElement;
  parent: HTMLElement | null;
  testId: string | null;
}

/**
 * Renders `children` inline on desktop viewports (>= 768px) and inside a dismissible Radix `Dialog` slide-over sheet
 * on narrow viewports (< 768px) with backdrop, Escape dismissal, and focus trapping.
 */
export function ResponsiveDrawer({
  open,
  onOpenChange,
  narrow,
  title,
  side = "left",
  fullWidth = false,
  contentId,
  testId,
  overlayTestId,
  fallbackFocus,
  className,
  children,
}: ResponsiveDrawerProps) {
  const wasOpen = useRef(false);
  const returnFocusTo = useRef<ReturnFocus | null>(null);
  if (narrow && open && !wasOpen.current && typeof document !== "undefined") {
    const active = document.activeElement;
    returnFocusTo.current =
      active instanceof HTMLElement && active !== document.body
        ? { el: active, parent: active.parentElement, testId: active.getAttribute("data-testid") }
        : null;
  }
  wasOpen.current = narrow && open;

  if (!narrow) return <>{children}</>;
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DrawerDialogContent
        id={contentId}
        data-testid={testId}
        overlayTestId={overlayTestId}
        side={side}
        fullWidth={fullWidth}
        className={className}
        onCloseAutoFocus={(e) => {
          const saved = returnFocusTo.current;
          returnFocusTo.current = null;
          let target: HTMLElement | null = null;
          if (saved?.el.isConnected) {
            target = saved.el;
          } else if (saved?.parent?.isConnected) {
            target = saved.testId
              ? saved.parent.querySelector<HTMLElement>(`[data-testid="${CSS.escape(saved.testId)}"]`)
              : saved.parent.querySelector<HTMLElement>("button, [tabindex]");
          }
          if (!target?.isConnected) target = fallbackFocus?.() ?? null;
          if (target?.isConnected) {
            e.preventDefault();
            target.focus();
          }
        }}
      >
        <DialogTitle className="sr-only">{title}</DialogTitle>
        {children}
      </DrawerDialogContent>
    </Dialog>
  );
}
