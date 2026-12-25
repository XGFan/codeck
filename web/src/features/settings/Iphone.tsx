import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Row, RowError, Section, SettingsPage, Switch } from "@/components/ui/setting";
import { api } from "@/ipc";
import { errorText } from "@/lib/errors";
import { queryKeys } from "@/queries";
import { PairDeviceDialog, PairedDevicesList } from "./LanPairing";

/** 「局域网访问」: this Mac as a Host on the LAN. What it listens on follows the network: read again while shown. */
function LanAccessRow() {
  const qc = useQueryClient();
  const [pairOpen, setPairOpen] = useState(false);
  const { data: status } = useQuery({
    queryKey: queryKeys.lanStatus,
    queryFn: () => api.lanStatus(),
    refetchInterval: 5000,
  });
  const toggle = useMutation({
    mutationFn: (on: boolean) => api.lanSetEnabled(on),
    onSuccess: async (next) => {
      // A refresh under way read the state before the switch.
      await qc.cancelQueries({ queryKey: queryKeys.lanStatus });
      qc.setQueryData(queryKeys.lanStatus, next);
    },
  });
  const enabled = toggle.isPending ? toggle.variables : (status?.enabled ?? false);
  return (
    <Row
      label="局域网访问"
      testId="set-lan-access"
      hint="开启后，配对过的设备可以经局域网连接这台 Mac 并操作 Session；关闭窗口不退出应用。"
      below={
        <>
          {status?.enabled && (status.addresses.length > 0 || !status.error) && (
            <div data-testid="lan-addresses" className="text-[12px] text-secondary select-text">
              {status.addresses.length > 0 ? `地址：${status.addresses.join("、")}` : "没有可用的局域网地址。"}
            </div>
          )}
          {status?.error && <RowError testId="lan-error">{status.error}</RowError>}
          {toggle.error && <RowError testId="lan-toggle-error">{errorText(toggle.error)}</RowError>}
          {enabled && status?.enabled && (
            <Button
              type="button"
              variant="outline"
              className="self-start"
              data-testid="lan-pair-button"
              onClick={() => setPairOpen(true)}
            >
              配对新设备
            </Button>
          )}
          <PairedDevicesList />
          <PairDeviceDialog open={pairOpen} onOpenChange={setPairOpen} />
        </>
      }
    >
      <Switch
        label="局域网访问"
        on={status ? enabled : null}
        onChange={(on) => !toggle.isPending && toggle.mutate(on)}
        testId="lan-access"
      />
    </Row>
  );
}

export function IphonePage() {
  return (
    <SettingsPage title="iPhone" desc="在 iPhone 上的 CoDeck 里查看和操作这台 Mac 的 Session。">
      <Section>
        <LanAccessRow />
      </Section>
    </SettingsPage>
  );
}
