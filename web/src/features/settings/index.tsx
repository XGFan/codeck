import {
  ArrowLeft,
  Bell,
  ChartColumn,
  Database,
  FileCheck,
  type LucideIcon,
  Settings,
  SlidersHorizontal,
  Smartphone,
  SquareTerminal,
} from "lucide-react";
import { Tabs } from "radix-ui";
import { type ReactNode, useEffect, useLayoutEffect, useRef } from "react";
import { Button } from "@/components/ui/button";
import { notifyAvailable } from "@/features/attention";
import { CcrpcSettings } from "@/features/connect";
import { DiagnosticsContent } from "@/features/diagnostics";
import { StatsPage } from "@/features/stats";
import { cn } from "@/lib/cn";
import { isComposingKey, popupOpen, useHotkey } from "@/lib/hotkeys";
import { type SettingsPageId, useUi } from "@/state/ui";
import { DataPage } from "./Data";
import { GeneralPage } from "./General";
import { IphonePage } from "./Iphone";
import { NotifyPage } from "./Notify";

interface PageDef {
  id: SettingsPageId;
  label: string;
  icon: LucideIcon;
  body: () => ReactNode;
}

const NAV: { id: string; title: string; pages: PageDef[] }[] = [
  { id: "usage", title: "用量", pages: [{ id: "stats", label: "统计", icon: ChartColumn, body: StatsPage }] },
  {
    id: "app",
    title: "应用",
    pages: [
      { id: "general", label: "通用", icon: SlidersHorizontal, body: GeneralPage },
      ...(notifyAvailable ? [{ id: "notify", label: "通知", icon: Bell, body: NotifyPage } as const] : []),
      { id: "iphone", label: "iPhone", icon: Smartphone, body: IphonePage },
    ],
  },
  {
    id: "claude-code",
    title: "Claude Code",
    pages: [
      { id: "data", label: "数据", icon: Database, body: DataPage },
      { id: "ccrpc", label: "ccrpc", icon: SquareTerminal, body: CcrpcSettings },
      { id: "compat", label: "格式兼容性", icon: FileCheck, body: DiagnosticsContent },
    ],
  },
];

const ROW =
  "flex h-[30px] w-full cursor-default items-center gap-[8px] rounded-lg px-[10px] text-left text-[13px] focus-ring-inset";

function isFocusableVisible(el: HTMLElement | null): el is HTMLElement {
  if (!el || !el.isConnected) return false;
  if (el.hasAttribute("disabled") || el.getAttribute("aria-disabled") === "true") return false;
  const style = getComputedStyle(el);
  if (style.visibility === "hidden" || style.display === "none") return false;
  return el.getClientRects().length > 0;
}

/** ⌘, opens 「设置」 where it was last, or leaves it. Mounted all the time; the pages only while open. */
export function SettingsRoot() {
  const page = useUi((s) => s.page);
  useHotkey(
    "Meta+,",
    () => {
      const ui = useUi.getState();
      ui.setPage(ui.page ? null : ui.lastPage);
    },
    { enableInInputs: true },
  );
  return page && <SettingsView page={page} />;
}

/**
 * 「设置」 takes the window over, as in ChatGPT: its pages at the left where the Session list was, the page at the right.
 * The conversation stays mounted under it, hidden (App.tsx): its place, a draft and the connection are there on return.
 */
function SettingsView({ page }: { page: SettingsPageId }) {
  const setPage = useUi((s) => s.setPage);
  const sidebarWidth = useUi((s) => s.sidebarWidth);
  const rootRef = useRef<HTMLDivElement>(null);
  const backRef = useRef<HTMLButtonElement>(null);
  const openerRef = useRef<HTMLElement | null>(null);
  const restoreTimerRef = useRef<number | null>(null);

  // Capture the opener once (StrictMode runs layout effects twice), move focus into the active tab on open,
  // and restore focus to the opener (or visible settings button) on close unless another overlay took focus.
  useLayoutEffect(() => {
    if (restoreTimerRef.current !== null) {
      window.clearTimeout(restoreTimerRef.current);
      restoreTimerRef.current = null;
    }

    const root = rootRef.current;
    if (openerRef.current === null) {
      const active = document.activeElement;
      if (
        active instanceof HTMLElement &&
        active !== document.body &&
        active !== document.documentElement &&
        !root?.contains(active)
      ) {
        openerRef.current = active;
      }
    }

    const activeTab = root?.querySelector<HTMLElement>(
      '[role="tab"][aria-selected="true"], [role="tab"][data-state="active"]',
    );
    (activeTab ?? backRef.current)?.focus();

    return () => {
      restoreTimerRef.current = window.setTimeout(() => {
        restoreTimerRef.current = null;
        if (useUi.getState().page != null || popupOpen()) return;
        const active = document.activeElement;
        if (active && active !== document.body && active !== document.documentElement) return;
        const opener = openerRef.current;
        if (isFocusableVisible(opener)) {
          opener.focus();
          return;
        }
        const fallback = document.querySelector<HTMLElement>('[data-testid="settings-button"]');
        if (isFocusableVisible(fallback)) {
          fallback.focus();
        }
      }, 0);
    };
  }, []);

  // Before the popups' own Esc (radix listens on the document): with one open the key is that one's.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || isComposingKey(e) || popupOpen()) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      setPage(null);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [setPage]);

  return (
    <Tabs.Root
      ref={rootRef}
      data-testid="settings"
      orientation="vertical"
      value={page}
      onValueChange={(v) => setPage(v as SettingsPageId)}
      className="absolute inset-0 z-20 flex bg-ground"
    >
      <nav
        aria-label="设置"
        style={{ width: sidebarWidth }}
        className="flex shrink-0 flex-col border-r border-border bg-list select-none"
      >
        {/* The traffic lights' strip, as over the Session list. */}
        <div data-tauri-drag-region="deep" className="h-10 shrink-0" />
        <div className="shrink-0 px-[6px]">
          <button
            ref={backRef}
            type="button"
            data-testid="settings-back"
            title="返回（Esc）"
            onClick={() => setPage(null)}
            className={cn(ROW, "text-text/78 hover:bg-selection")}
          >
            <ArrowLeft size={15} strokeWidth={1.6} className="shrink-0 text-secondary" aria-hidden />
            返回
          </button>
        </div>
        <Tabs.List
          aria-label="设置分类"
          className="flex min-h-0 flex-1 flex-col gap-[14px] overflow-y-auto px-[6px] pt-[14px] pb-[10px]"
        >
          {NAV.map((g) => {
            const headingId = `settings-group-${g.id}`;
            return (
              <div key={g.id} role="presentation" className="flex flex-col">
                <div
                  id={headingId}
                  aria-hidden="true"
                  className="flex h-[26px] items-center px-[10px] text-[11px] font-medium text-tertiary"
                >
                  {g.title}
                </div>
                {g.pages.map((p) => (
                  <Tabs.Trigger
                    key={p.id}
                    value={p.id}
                    aria-describedby={headingId}
                    onClick={() => setPage(p.id)}
                    className={cn(
                      ROW,
                      "text-text/78 hover:bg-text/4 data-[state=active]:bg-selection data-[state=active]:text-text",
                    )}
                  >
                    <p.icon size={15} strokeWidth={1.6} className="shrink-0 text-secondary" aria-hidden />
                    {p.label}
                  </Tabs.Trigger>
                ))}
              </div>
            );
          })}
        </Tabs.List>
      </nav>
      <main className="relative min-w-0 flex-1">
        <div data-tauri-drag-region="deep" className="absolute inset-x-0 top-0 z-10 h-10" />
        {NAV.flatMap((g) => g.pages).map((p) => (
          <Tabs.Content key={p.id} value={p.id} className="h-full overflow-y-auto focus-ring-inset">
            <p.body />
          </Tabs.Content>
        ))}
      </main>
    </Tabs.Root>
  );
}

/** Gear button that opens 「设置」; placed by the app shell. */
export function SettingsButton({ className }: { className?: string }) {
  return (
    <Button
      variant="ghost"
      size="icon"
      aria-label="设置"
      title="设置（⌘,）"
      className={className}
      onClick={() => useUi.getState().setPage(useUi.getState().lastPage)}
      data-testid="settings-button"
    >
      <Settings size={15} strokeWidth={1.6} aria-hidden />
    </Button>
  );
}
