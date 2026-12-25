import { useEffect } from "react";
import { errorText } from "@/lib/errors";
import { MAIN_SCOPE, useUi } from "@/state/ui";
import { useSessionFind } from "./useSessionFind";

/** The iPhone app's find: its bar is native, the page finds and tells where it stands (`find`). */
export function NativeFind() {
  const show = useUi((s) => s.findOpen && s.sessionId != null);
  const query = useUi((s) => s.findQuery);
  const { matches, at, step, error } = useSessionFind(show, query, MAIN_SCOPE);

  useEffect(() => {
    const page = window.codeckPage;
    if (!page) return;
    page.find = (q) => useUi.setState(q == null ? { findOpen: false } : { findOpen: true, findQuery: q });
    page.findStep = step;
  });

  const total = matches?.length ?? null;
  const failure = error ? `查找失败：${errorText(error)}` : null;
  useEffect(() => {
    if (show)
      window.webkit?.messageHandlers?.codeck?.postMessage({ type: "find", query, total, index: at, error: failure });
  }, [show, query, total, at, failure]);
  return null;
}
