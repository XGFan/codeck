import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Row, RowError, Section, SettingsPage } from "@/components/ui/setting";
import { api } from "@/ipc";
import type { DataRootSource } from "@/ipc/bindings";
import { errorText } from "@/lib/errors";
import { formatCount } from "@/lib/format";
import { queryKeys, useAppInfo, useIndexStatus } from "@/queries";
import { useUi } from "@/state/ui";

const SOURCE_LABEL: Record<DataRootSource, string> = {
  settings: "设置",
  env: "环境变量 CLAUDE_CONFIG_DIR",
  default: "默认",
};

export function DataPage() {
  const qc = useQueryClient();
  const { data: info } = useAppInfo();
  const { data: status } = useIndexStatus();
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (info) setDraft(info.dataRoot);
  }, [info]);

  const setRoot = useMutation({
    mutationFn: (path: string | null) => api.setDataRoot(path),
    onSuccess: (next) => {
      setError(null);
      // Everything cached came from the previous root: drop the selection and reset every query
      // (active ones refetch) except the app info set here and the pushed index status.
      useUi.getState().selectSession(null);
      void qc.resetQueries({
        predicate: (q) =>
          q.queryKey[0] !== "appInfo" && q.queryKey[0] !== "indexStatus" && q.queryKey[0] !== "planUsage",
      });
      qc.setQueryData(queryKeys.appInfo, next);
    },
    onError: (e) => setError(errorText(e)),
  });
  const rebuild = useMutation({
    mutationFn: () => api.rebuildIndex(),
    onSuccess: () => setError(null),
    onError: (e) => setError(errorText(e)),
  });

  if (!info) return null;
  const busy = status?.phase === "scanning" || status?.phase === "indexingText" || rebuild.isPending;
  const trimmed = draft.trim();
  const canApply = trimmed !== "" && trimmed !== info.dataRoot && !setRoot.isPending;
  const statusText = !status
    ? "…"
    : status.phase === "error"
      ? `索引失败${status.error ? ` · ${status.error}` : ""}`
      : status.phase === "scanning"
        ? `正在扫描 ${formatCount(status.filesDone)} / ${formatCount(status.filesTotal)} 个文件`
        : status.phase === "indexingText"
          ? "正在建立搜索索引"
          : `已索引 ${formatCount(status.sessionsTotal)} 个 Session${status.textReady ? "" : " · 搜索索引未完成"}`;

  return (
    <SettingsPage title="数据" desc="CoDeck 从哪里读 Claude Code 的记录，索引存在哪里。">
      <Section>
        <Row
          label="数据目录"
          testId="set-root"
          hint={
            <>
              <code data-testid="set-root-path" className="font-mono break-all">
                {info.dataRoot}
              </code>
              <span data-testid="set-root-source" className="ml-2">
                来源：{SOURCE_LABEL[info.dataRootSource]}
              </span>
            </>
          }
          below={
            <>
              {!info.dataRootExists && <RowError>该目录不存在</RowError>}
              <form
                className="flex items-center gap-2"
                onSubmit={(e) => {
                  e.preventDefault();
                  if (canApply) setRoot.mutate(trimmed);
                }}
              >
                <Input
                  aria-label="数据目录路径"
                  data-testid="set-root-input"
                  className="min-w-0 flex-1 font-mono text-[12px]"
                  value={draft}
                  onChange={(e) => setDraft(e.target.value)}
                  placeholder="/Users/…/.claude"
                  spellCheck={false}
                />
                <Button type="submit" variant="outline" disabled={!canApply} data-testid="set-root-apply">
                  应用
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  disabled={info.dataRootSource !== "settings" || setRoot.isPending}
                  onClick={() => setRoot.mutate(null)}
                  data-testid="set-root-reset"
                >
                  恢复默认
                </Button>
              </form>
            </>
          }
        />
        <Row label="缓存目录" testId="set-cache" hint={<code className="font-mono break-all">{info.cacheDir}</code>} />
        <Row
          label="索引"
          testId="set-index"
          hint={
            <span data-testid="set-index-status" className={status?.phase === "error" ? "text-error select-text" : ""}>
              {statusText}
            </span>
          }
        >
          <Button variant="outline" disabled={busy} onClick={() => rebuild.mutate()} data-testid="set-rebuild">
            重建索引
          </Button>
        </Row>
      </Section>
      {error && (
        <div role="alert" data-testid="set-error" className="text-[12px] text-error">
          {error}
        </div>
      )}
    </SettingsPage>
  );
}
