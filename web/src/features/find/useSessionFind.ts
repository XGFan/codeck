import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FindMatch, FindRequest, TranscriptScope } from "@/ipc/bindings";
import { useFind } from "@/queries";
import { useUi } from "@/state/ui";
import { scrollToNode } from "../transcript/Transcript";
import { requestFullOutput } from "../transcript/tools";

const NO_MATCHES: FindMatch[] = [];
const HIGHLIGHT = "cv-find";

/**
 * Finds `query` in the open Session (`find_in_session`) while `show`: jumps to its first match, then `step`s through
 * them; every occurrence is marked in the text. `matches` is undefined until the answer for this very query is in.
 */
export function useSessionFind(show: boolean, query: string, scope: TranscriptScope) {
  const sessionId = useUi((s) => s.sessionId);
  const index = useUi((s) => s.findIndex);
  const showHidden = useUi((s) => s.showHidden);
  const branchChoices = useUi((s) => s.branchChoices);
  const go = useCallback(
    (list: FindMatch[], i: number) => {
      const m = list[i];
      if (!m) return;
      useUi.getState().setFindIndex(i);
      const loc = m.location;
      const toolUseId = loc.kind === "toolInput" || loc.kind === "toolOutput" ? loc.toolUseId : undefined;
      // A14e: output previews may be truncated; make the renderer load the full text before we point at it.
      if (loc.kind === "toolOutput") requestFullOutput(m.nodeId, loc.toolUseId);
      scrollToNode({
        scope,
        nodeId: m.nodeId,
        toolUseId,
        thinking: loc.kind === "thinking",
        flashMs: null,
      });
    },
    [scope],
  );

  // Debounced search through react-query, so live appends (`useBackendEvents`) refresh the matches.
  const [debounced, setDebounced] = useState(query);
  useEffect(() => {
    const t = window.setTimeout(() => setDebounced(query), 180);
    return () => window.clearTimeout(t);
  }, [query]);
  const req = useMemo<FindRequest | null>(
    () =>
      show && sessionId && debounced.trim()
        ? { sessionId, scope, branchChoices, includeHidden: showHidden, query: debounced }
        : null,
    [show, sessionId, debounced, scope, branchChoices, showHidden],
  );
  const find = useFind(req);
  // Results of the request for the confirmed, debounced query (not the previous request's placeholder).
  const current = debounced === query && !find.isPlaceholderData ? find.data : undefined;
  const matches = current?.matches ?? NO_MATCHES;
  const error = debounced === query && req ? find.error : null;

  // A fresh request jumps to its first match; a live refresh of the same request keeps the position.
  const goRef = useRef(go);
  goRef.current = go;
  const jumped = useRef<FindRequest | null>(null);
  useEffect(() => {
    if (!current || !req || jumped.current === req) return;
    jumped.current = req;
    useUi.getState().setFindIndex(0);
    goRef.current(current.matches, 0);
  }, [current, req]);

  // Closing (or leaving the session) drops the persistent highlight and the text marks.
  useEffect(() => {
    if (!show) {
      jumped.current = null;
      useUi.getState().setHighlight(null);
    }
  }, [show]);
  useTextMarks(show ? query : "");

  const at = Math.min(index, matches.length - 1);
  const step = (d: 1 | -1) => {
    if (!matches.length) return;
    go(matches, (at + d + matches.length) % matches.length);
  };

  return { matches: current?.matches, at, step, error };
}

/** Marks every occurrence of `query` in the rendered transcript text via the CSS Custom Highlight API (no DOM edits). */
function useTextMarks(query: string) {
  useEffect(() => {
    const reg =
      typeof CSS !== "undefined" ? (CSS as unknown as { highlights?: Map<string, unknown> }).highlights : undefined;
    const HL = (globalThis as unknown as { Highlight?: new (...r: Range[]) => unknown }).Highlight;
    if (!reg || !HL) return;
    const q = query.trim().toLowerCase();
    if (!q) {
      reg.delete(HIGHLIGHT);
      return;
    }
    let raf = 0;
    const paint = () => {
      const ranges: Range[] = [];
      for (const root of document.querySelectorAll("[data-scope]")) {
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
        for (let n = walker.nextNode(); n; n = walker.nextNode()) {
          const hay = n.nodeValue!.toLowerCase();
          for (let at = hay.indexOf(q); at >= 0; at = hay.indexOf(q, at + q.length)) {
            const r = document.createRange();
            r.setStart(n, at);
            r.setEnd(n, at + q.length);
            ranges.push(r);
          }
        }
      }
      reg.set(HIGHLIGHT, new HL(...ranges));
    };
    const schedule = () => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(paint);
    };
    schedule();
    const mo = new MutationObserver(schedule);
    mo.observe(document.body, { childList: true, subtree: true, characterData: true });
    return () => {
      cancelAnimationFrame(raf);
      mo.disconnect();
      reg.delete(HIGHLIGHT);
    };
  }, [query]);
}
