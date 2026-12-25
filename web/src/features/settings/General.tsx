import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { Row, RowError, Section, Segmented, SettingsPage, Switch } from "@/components/ui/setting";
import { notifyAvailable } from "@/features/attention";
import { formatAnchorReset, PLAN_ENABLED, useCycleRule } from "@/features/quota";
import { api } from "@/ipc";
import { errorText } from "@/lib/errors";
import { setThemePref, type ThemePref, useThemePref } from "@/lib/theme";
import { useAppInfo } from "@/queries";
import { CONV_WIDTH, useUi } from "@/state/ui";

const THEMES: { value: ThemePref; label: string }[] = [
  { value: "auto", label: "自动" },
  { value: "light", label: "浅色" },
  { value: "dark", label: "暗色" },
];
const WEEKDAY_NAMES = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];
const pad = (n: number) => String(n).padStart(2, "0");

/** 「统计周期」: when the stats' 本周期 starts over (local weekday and time). */
function WeeklyResetRow() {
  const reset = useUi((s) => s.weeklyReset);
  const setReset = useUi((s) => s.setWeeklyReset);
  const { anchorMs } = useCycleRule();
  const field = "h-7 rounded-md border border-border bg-ground px-2 text-[13px] text-text focus-ring";
  return (
    <Row
      label="统计周期"
      testId="set-cycle"
      hint={
        <>
          统计页的「本周期」从最近一次重置算起，按本机时区。
          {anchorMs != null && (
            <div data-testid="set-cycle-plan-note">
              已跟随订阅的每周重置（{formatAnchorReset(anchorMs)}）；读不到额度时用这里的设置
            </div>
          )}
        </>
      }
    >
      <div className="flex items-center gap-2">
        <select
          aria-label="重置日"
          className={field}
          value={reset.weekday}
          onChange={(e) => setReset({ ...reset, weekday: Number(e.target.value) })}
        >
          {WEEKDAY_NAMES.map((n, i) => (
            <option key={n} value={i}>
              {n}
            </option>
          ))}
        </select>
        <input
          type="time"
          aria-label="重置时间"
          className={field}
          value={`${pad(Math.floor(reset.minutes / 60))}:${pad(reset.minutes % 60)}`}
          onChange={(e) => {
            const [h, m] = e.target.value.split(":").map(Number);
            if (Number.isFinite(h) && Number.isFinite(m)) setReset({ ...reset, minutes: h * 60 + m });
          }}
        />
      </div>
    </Row>
  );
}

/** The conversation column's width (`CONV_WIDTH`), centered in the pane; narrower panes narrow it too. */
function ConvWidthRow() {
  const width = useUi((s) => s.convWidth);
  const setWidth = useUi((s) => s.setConvWidth);
  return (
    <Row label="对话宽度" testId="set-conv-width" hint="对话记录与输入区的宽度，居中显示；窗口窄时随之变窄。">
      <div className="flex items-center gap-2.5">
        <input
          type="range"
          aria-label="对话宽度"
          min={CONV_WIDTH.min}
          max={CONV_WIDTH.max}
          step={20}
          value={width}
          onChange={(e) => setWidth(Number(e.target.value))}
          className="w-40 accent-accent"
        />
        <span data-testid="conv-width-value" className="w-[60px] text-right whitespace-nowrap tabular-nums">
          {width} px
        </span>
        <Button variant="outline" disabled={width === CONV_WIDTH.default} onClick={() => setWidth(CONV_WIDTH.default)}>
          恢复默认
        </Button>
      </div>
    </Row>
  );
}

/** 「缓存保活」: minutes an idle Live Session's prompt cache goes unused before the Host refreshes it (0 = off). */
function KeepAliveRow() {
  const qc = useQueryClient();
  const { data: minutes } = useQuery({ queryKey: ["keepAliveMinutes"], queryFn: () => api.keepAliveMinutes() });
  const save = useMutation({
    mutationFn: (m: number) => api.setKeepAliveMinutes(m),
    onSuccess: (m) => qc.setQueryData(["keepAliveMinutes"], m),
  });
  return (
    <Row
      label="缓存保活"
      testId="set-keep-alive"
      hint="ToH 里的 Session 空闲这么久、缓存还没过期（1 小时）时，自动发一条 /btw 续上缓存；/btw 不进对话记录。"
      below={save.error && <RowError>{errorText(save.error)}</RowError>}
    >
      <Segmented
        label="缓存保活"
        value={String(minutes ?? "")}
        options={[
          { value: "0", label: "关闭" },
          ...[30, 40, 50].map((m) => ({ value: String(m), label: `${m} 分钟` })),
        ]}
        onChange={(v) => save.mutate(Number(v))}
        testId="keep-alive"
      />
    </Row>
  );
}

/** 「断线自动继续」: a turn cut off mid-response is continued once (the Host does it). */
function AutoContinueRow() {
  const qc = useQueryClient();
  const { data: on } = useQuery({ queryKey: ["autoContinue"], queryFn: () => api.autoContinue() });
  const save = useMutation({
    mutationFn: (v: boolean) => api.setAutoContinue(v),
    onSuccess: (v) => qc.setQueryData(["autoContinue"], v),
  });
  return (
    <Row
      label="断线自动继续"
      testId="set-auto-continue"
      hint="回复中途断线时自动发一次 continue；这一轮又断了就不再发。"
      below={save.error && <RowError>{errorText(save.error)}</RowError>}
    >
      <Switch label="断线自动继续" on={on ?? null} onChange={(v) => save.mutate(v)} testId="auto-continue" />
    </Row>
  );
}

export function GeneralPage() {
  const { data: info } = useAppInfo();
  const theme = useThemePref();
  const autoConnect = useUi((s) => s.autoConnect);
  const setAutoConnect = useUi((s) => s.setAutoConnect);
  const quotaAuto = useUi((s) => s.quotaAutoRefresh);
  const setQuotaAuto = useUi((s) => s.setQuotaAutoRefresh);
  return (
    <SettingsPage title="通用">
      <Section title="外观">
        <Row label="界面主题" testId="set-theme" hint="「自动」跟随系统的外观设置。">
          <Segmented label="界面主题" value={theme} options={THEMES} onChange={setThemePref} testId="theme" />
        </Row>
        <ConvWidthRow />
      </Section>
      <Section title="Session">
        <Row
          label="自动 Connect"
          testId="set-auto-connect"
          hint="打开可以 Connect 的 Session 时自动 Connect；Disconnect 后要再次打开才会再连。"
        >
          <Switch label="自动 Connect" on={autoConnect} onChange={setAutoConnect} testId="auto-connect" />
        </Row>
        {notifyAvailable && (
          <>
            <AutoContinueRow />
            <KeepAliveRow />
          </>
        )}
      </Section>
      <Section title="额度与统计">
        {PLAN_ENABLED && (
          <Row
            label="自动刷新额度"
            testId="set-quota-refresh"
            hint="开启时，有 Session 在工作才每 5 分钟读一次订阅额度；关闭后只在点开额度时读。"
          >
            <Switch label="自动刷新额度" on={quotaAuto} onChange={setQuotaAuto} testId="quota-auto-refresh" />
          </Row>
        )}
        <WeeklyResetRow />
      </Section>
      <Section title="关于">
        <Row label="应用版本" testId="set-version">
          <span className="text-secondary select-text">{info?.version ?? "…"}</span>
        </Row>
        <Row label="索引 Schema 版本" testId="set-schema">
          <span className="text-secondary select-text">{info?.schemaVersion ?? "…"}</span>
        </Row>
      </Section>
    </SettingsPage>
  );
}
