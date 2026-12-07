import { useEffect, useRef, useState } from "react";
import type { ChartHandle, ChartOption } from "@/lib/echarts";
import { useTheme } from "@/lib/theme";

/** Follows the app theme (src/lib/theme.ts). */
export const useDark = (): boolean => useTheme() === "dark";

interface Props {
  option: ChartOption;
  height: number;
  label: string;
  testId?: string;
  onPick?: (params: { data?: unknown; name?: string; seriesName?: string; dataIndex?: number }) => void;
}

export function Chart({ option, height, label, testId, onPick }: Props) {
  const el = useRef<HTMLDivElement>(null);
  const chart = useRef<ChartHandle | null>(null);
  const pick = useRef(onPick);
  const latest = useRef(option);
  const [failed, setFailed] = useState(false);
  pick.current = onPick;
  latest.current = option;

  useEffect(() => {
    const target = el.current;
    if (!target) return;
    let disposed = false;
    // Statistics text and controls render immediately; the main window does not load ECharts.
    void import("@/lib/echarts")
      .then(({ createChart }) => {
        if (disposed) return;
        const c = createChart(target);
        chart.current = c;
        c.onClick((p) => pick.current?.(p as never));
        c.setOption(latest.current);
      })
      .catch(() => {
        if (!disposed) setFailed(true);
      });
    return () => {
      disposed = true;
      chart.current?.dispose();
      chart.current = null;
    };
  }, []);

  useEffect(() => {
    chart.current?.setOption(option);
  }, [option]);

  return (
    <div ref={el} role="img" aria-label={label} data-testid={testId} style={{ height, width: "100%" }}>
      {failed && <p className="p-2 text-[12px] text-secondary">图表加载失败</p>}
    </div>
  );
}
