import {
  ArrowLeft,
  Bell,
  ChartColumn,
  Database,
  FileCheck,
  type LucideIcon,
  Menu,
  Settings,
  SlidersHorizontal,
  Smartphone,
  SquareTerminal,
  X,
} from "lucide-react";
import { Tabs } from "radix-ui";
import { type ReactNode, useEffect, useLayoutEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { notifyAvailable } from "@/features/attention";
import { CcrpcSettings } from "@/features/connect";
import { DiagnosticsContent } from "@/features/diagnostics";
import { ResponsiveDrawer, TOOL_CLASS, useNarrowViewport } from "@/features/layout";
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

const NAV: { title: string; pages: PageDef[] }[] = [
  { title: "用量", pages: [{ id: "stats", label: "统计", icon: ChartColumn, body: StatsPage }] },
  {
    title: "应用",
    pages: [
      { id: "general", label: "通用", icon: SlidersHorizontal, body: GeneralPage },
      ...(notifyAvailable ? [{ id: "notify", label: "通知", icon: Bell, body: NotifyPage } as const] : []),
      { id: "iphone", label: "iPhone", icon: Smartphone, body: IphonePage },
    ],
  },
  {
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
  const narrow = useNarrowViewport();
  const [navOpen, setNavOpen] = useState(false);

  const currentLabel = NAV.flatMap((g) => g.pages).find((p) => p.id === page)?.label ?? "设置";

  // What had the keyboard has it again on return (once it is shown). Until then nothing has: Tab starts at 「返回」, and
  // no page's row is ringed for being clicked after ⌘,.
  useLayoutEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    before?.blur();
    return () => void setTimeout(() => before?.isConnected && before.focus(), 0);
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

  const pickPage = (next: SettingsPageId) => {
    setPage(next);
    if (narrow) setNavOpen(false);
  };

  return (
    <Tabs.Root
      data-testid="settings"
      orientation="vertical"
      value={page}
      onValueChange={(v) => pickPage(v as SettingsPageId)}
      className="absolute inset-0 z-20 flex bg-ground"
    >
      <ResponsiveDrawer
        open={navOpen}
        onOpenChange={setNavOpen}
        narrow={narrow}
        title="设置导航"
        contentId="settings-nav-drawer"
        overlayTestId="settings-drawer-backdrop"
      >
        <nav
          aria-label="设置"
          style={narrow ? undefined : { width: sidebarWidth }}
          className={cn(
            "flex flex-col bg-list select-none",
            narrow ? "h-full w-full" : "shrink-0 border-r border-border",
          )}
        >
          {narrow ? (
            <div className="flex h-10 shrink-0 items-center justify-between px-3">
              <span className="text-[12px] font-medium text-secondary">设置</span>
              <button
                type="button"
                data-testid="settings-drawer-close"
                aria-label="关闭设置导航"
                onClick={() => setNavOpen(false)}
                className={TOOL_CLASS}
              >
                <X size={15} strokeWidth={1.8} aria-hidden />
              </button>
            </div>
          ) : (
            <>
              {/* The traffic lights' strip, as over the Session list. */}
              <div data-tauri-drag-region="deep" className="h-10 shrink-0" />
              <div className="shrink-0 px-[6px]">
                <button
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
            </>
          )}
          <Tabs.List className="flex min-h-0 flex-1 flex-col gap-[14px] overflow-y-auto px-[6px] pt-[14px] pb-[10px]">
            {NAV.map((g) => (
              <div key={g.title} role="presentation" className="flex flex-col">
                <div
                  role="presentation"
                  className="flex h-[26px] items-center px-[10px] text-[11px] font-medium text-tertiary"
                >
                  {g.title}
                </div>
                {g.pages.map((p) => (
                  <Tabs.Trigger
                    key={p.id}
                    value={p.id}
                    // A click does not take the keyboard: after ⌘, WebKit would ring the row it lands on.
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => pickPage(p.id)}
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
            ))}
          </Tabs.List>
        </nav>
      </ResponsiveDrawer>
      <main className={cn("relative min-w-0 flex-1", narrow && "flex flex-col")}>
        {narrow ? (
          <div
            data-testid="settings-mobile-header"
            className="flex h-11 shrink-0 items-center justify-between gap-2 border-b border-border bg-ground px-3"
          >
            <button
              type="button"
              data-testid="settings-menu-button"
              aria-label="打开设置导航"
              aria-expanded={navOpen}
              aria-controls="settings-nav-drawer"
              onClick={() => setNavOpen(true)}
              className={TOOL_CLASS}
            >
              <Menu size={16} strokeWidth={1.6} aria-hidden />
            </button>
            <span className="min-w-0 flex-1 truncate text-[14px] font-semibold text-text">{currentLabel}</span>
            <button
              type="button"
              data-testid="settings-back"
              title="返回（Esc）"
              onClick={() => setPage(null)}
              className="flex h-7 shrink-0 items-center gap-1 rounded-md px-2 text-[13px] text-text/78 hover:bg-selection focus-ring"
            >
              <ArrowLeft size={14} strokeWidth={1.6} className="shrink-0 text-secondary" aria-hidden />
              返回
            </button>
          </div>
        ) : (
          <div data-tauri-drag-region="deep" className="absolute inset-x-0 top-0 z-10 h-10" />
        )}
        {NAV.flatMap((g) => g.pages).map((p) => (
          <Tabs.Content
            key={p.id}
            value={p.id}
            className={cn(narrow ? "min-h-0 flex-1" : "h-full", "overflow-y-auto focus-ring-inset")}
          >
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
