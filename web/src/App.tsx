import { useUi } from "@/state/ui";
import { ConnectPanel, ConnectRoot, ElsewhereBanner } from "@/features/connect";
import { useDeepLinks } from "@/features/deep-link";
import { FindBar } from "@/features/find";
import { SidebarResizer, Toolbar, useSessionsHidden } from "@/features/layout";
import { Outline } from "@/features/outline";
import { QuotaNavButton } from "@/features/quota";
import { SearchOverlay } from "@/features/search";
import { SessionHeader } from "@/features/header";
import { SessionList } from "@/features/sessions";
import { SettingsButton, SettingsRoot } from "@/features/settings";
import { StatusBar } from "@/features/statusbar";
import { SubagentPanel } from "@/features/subagent-panel";
import { useTerminalWindows } from "@/features/terminal/windows";
import { TranscriptView } from "@/features/transcript";
import { cn } from "@/lib/cn";

export default function App() {
  const sessionId = useUi((s) => s.sessionId);
  const hideList = useSessionsHidden().hidden;
  // The conversation column's width, for the transcript and the input area under it.
  const convWidth = useUi((s) => s.convWidth);
  const sidebarWidth = useUi((s) => s.sidebarWidth);
  const covered = useUi((s) => s.page != null);
  useDeepLinks();
  useTerminalWindows();

  return (
    <>
      <SettingsRoot />
      <div
        // Under 「设置」 it stays as it is, only not shown (nor reached by the keyboard).
        className={cn("grid h-full grid-cols-[minmax(0,1fr)] grid-rows-[1fr]", covered && "invisible")}
        style={{ "--conv-w": `${convWidth}px` } as React.CSSProperties}
      >
        <div className="grid min-h-0" style={{ gridTemplateColumns: `${hideList ? 0 : sidebarWidth}px 1fr` }}>
          <section
            data-testid="pane-sessions"
            aria-hidden={hideList || undefined}
            className={cn(
              "relative flex min-h-0 flex-col border-r border-border bg-list",
              hideList && "invisible overflow-hidden border-r-0",
            )}
          >
            <SessionList />
            {!hideList && <StatusBar />}
            {!hideList && <SidebarResizer />}
          </section>

          <main data-testid="pane-conversation" className="flex min-h-0 min-w-0 flex-col bg-ground">
            {!sessionId && <div data-tauri-drag-region="deep" className="h-[52px] shrink-0" />}
            <SessionHeader />
            {/* Under the header: the top strip is the title bar, where the toolbar floats once the list is hidden. */}
            <ElsewhereBanner />
            <FindBar />
            <div className="flex min-h-0 flex-1">
              {/* The input area floats over the foot of the transcript, as wide as it; the outline over its left margin. */}
              <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
                <TranscriptView />
                {/* The transcript scrolls away under the header, without a line between them. */}
                <div
                  aria-hidden
                  className="pointer-events-none absolute top-0 right-3 left-0 h-4 bg-gradient-to-b from-ground to-transparent"
                />
                <ConnectPanel />
                <Outline />
              </div>
              <SubagentPanel />
            </div>
          </main>
        </div>
        <Toolbar>
          {/* With the list hidden, its foot's buttons join the toolbar. */}
          {hideList && (
            <>
              <SettingsButton className="size-7 text-secondary" />
              <QuotaNavButton side="bottom" />
            </>
          )}
        </Toolbar>
        <ConnectRoot />
        {/* Overlays: portal/fixed based; wrapped so placeholder stubs stay out of the layout. */}
        <div className="fixed right-0 bottom-0 size-0 overflow-hidden">
          <SearchOverlay />
        </div>
      </div>
    </>
  );
}
