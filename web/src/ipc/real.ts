import { getCurrentWindow } from "@tauri-apps/api/window";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { getCurrent, onOpenUrl } from "@tauri-apps/plugin-deep-link";
import { open } from "@tauri-apps/plugin-dialog";
import type { InMsg, LsEntry } from "@/ipc/protocol/ccrpc";
import { parseHaaWorkers } from "@/ipc/protocol/haa";
import type { Api } from "./api";
import { commands, events } from "./bindings";

export function createRealApi(): Api {
  return {
    getAppInfo: commands.getAppInfo,
    setDataRoot: commands.setDataRoot,
    getIndexStatus: commands.getIndexStatus,
    rebuildIndex: commands.rebuildIndex,
    listProjects: commands.listProjects,
    getSidebarProjects: commands.getSidebarProjects,
    setSidebarProjects: commands.setSidebarProjects,
    listSessions: commands.listSessions,
    getSessionSummaries: commands.getSessionSummaries,
    getSession: commands.getSession,
    getTurnStats: commands.getTurnStats,
    getTranscript: commands.getTranscript,
    getTranscriptChanges: commands.getTranscriptChanges,
    getToolDetail: commands.getToolDetail,
    getImage: commands.getImage,
    search: commands.search,
    resolveJump: commands.resolveJump,
    findInSession: commands.findInSession,
    revealSessionFile: commands.revealSessionFile,
    syncSession: commands.syncSession,
    getStats: commands.getStats,
    getDiagnostics: commands.getDiagnostics,
    listSlashCommands: (cwd, refresh) => commands.listSlashCommands(cwd, refresh ?? null),
    slashView: commands.slashView,
    exportMarkdown: commands.exportMarkdown,
    completePaths: commands.completePaths,
    onIndexStatus: (cb) => events.indexStatusEvent.listen((e) => cb(e.payload)),
    onSessionsChanged: (cb) => events.sessionsChangedEvent.listen((e) => cb(e.payload)),
    onLiveChanged: (cb) => events.liveChangedEvent.listen((e) => cb(e.payload)),
    onWorkerFilesChanged: (cb) => events.workerFilesChangedEvent.listen((e) => cb(e.payload.sessionIds)),
    onPricesChanged: (cb) => events.pricesChangedEvent.listen(() => cb()),
    onOpenUrl: async (cb) => {
      const unlisten = await onOpenUrl(cb);
      // A link that launched the app came before any listener. (It stays current: a reload opens it again.)
      const current = await getCurrent();
      if (current) cb(current);
      return unlisten;
    },
    copyText: writeText,
    setWindowTheme: (theme) => getCurrentWindow().setTheme(theme),
    ccrpcInfo: commands.ccrpcInfo,
    ccrpcSetAnalyzer: commands.ccrpcSetAnalyzer,
    ccrpcTestAnalyzer: commands.ccrpcTestAnalyzer,
    ccrpcAnalyzerRecords: commands.ccrpcAnalyzerRecords,
    ccrpcOpenAnalyzerRecords: commands.ccrpcOpenAnalyzerRecords,
    ccrpcSetLaunchRules: commands.ccrpcSetLaunchRules,
    ccrpcSetHideNewPanes: commands.ccrpcSetHideNewPanes,
    ccrpcSetPaneHidden: async (holderId, hidden) => void (await commands.ccrpcSetPaneHidden(holderId, hidden)),
    ccrpcWatchSessions: async (on) => void (await commands.ccrpcWatchSessions(on)),
    ccrpcConnect: commands.ccrpcConnect,
    ccrpcNew: commands.ccrpcNew,
    ccrpcResume: commands.ccrpcResume,
    ccrpcFork: commands.ccrpcFork,
    ccrpcSend: async (conn, msg) => void (await commands.ccrpcSend(conn, JSON.stringify(msg))),
    ccrpcDisconnect: async (conn) => void (await commands.ccrpcDisconnect(conn)),
    ccrpcGuiLog: async (conn, text) => void (await commands.ccrpcGuiLog(conn, text)),
    ccrpcLogDir: commands.ccrpcLogDir,
    ccrpcSaveImage: commands.ccrpcSaveImage,
    pickDir: async () => {
      const r = await open({ directory: true, multiple: false });
      return typeof r === "string" ? r : null;
    },
    setBadge: (count) => getCurrentWindow().setBadgeCount(count > 0 ? count : undefined),
    keepAliveMinutes: commands.keepAliveMinutes,
    setKeepAliveMinutes: commands.setKeepAliveMinutes,
    autoContinue: commands.autoContinue,
    setAutoContinue: commands.setAutoContinue,
    onKeepAlive: (cb) => events.keepAliveEvent.listen(({ payload }) => cb(payload)),
    // The shell brings the window back (`notify::init` in lib.rs); the link says which Session to open.
    onNotificationClick: (cb) => events.notificationClickEvent.listen(({ payload }) => cb(payload.url)),
    setViewing: async (sessionId) => void (await commands.setViewing(sessionId)),
    attentionDone: commands.attentionDone,
    onAttention: (cb) => events.attentionEvent.listen(({ payload }) => cb(payload.done)),
    notifySettings: commands.notifySettings,
    setNotifySettings: commands.setNotifySettings,
    testBark: async (server, deviceKey) => void (await commands.testBark(server, deviceKey)),
    onCcrpcLine: (cb) =>
      events.ccrpcLineEvent.listen(({ payload }) => {
        let msg: InMsg;
        try {
          msg = JSON.parse(payload.line) as InMsg;
        } catch {
          return;
        }
        cb(payload.conn, msg);
      }),
    onCcrpcExit: (cb) => events.ccrpcExitEvent.listen(({ payload }) => cb(payload.conn, payload.code, payload.stderr)),
    onCcrpcLs: (cb) =>
      events.ccrpcLsEvent.listen(({ payload }) => {
        let ls: LsEntry[];
        try {
          ls = JSON.parse(payload.ls) as LsEntry[];
        } catch {
          return;
        }
        cb(ls);
      }),
    onCcrpcLsEnded: (cb) => events.ccrpcLsEndedEvent.listen(({ payload }) => cb(payload.message)),
    connectSnapshot: commands.connectSnapshot,
    onCcrpcRemoteConn: (cb) => events.ccrpcRemoteConnEvent.listen(({ payload }) => cb(payload.conn, payload.holderId)),
    onCcrpcClosing: (cb) => events.ccrpcClosingEvent.listen(({ payload }) => cb(payload.conn)),
    lanStatus: commands.lanStatus,
    lanSetEnabled: commands.lanSetEnabled,
    lanPairStart: commands.lanPairStart,
    lanPairCancel: async (id) => void (await commands.lanPairCancel(id)),
    lanDevices: commands.lanDevices,
    lanRemoveDevice: async (id) => void (await commands.lanRemoveDevice(id)),
    onLanDevices: (cb) => events.lanDevicesEvent.listen(({ payload }) => cb(payload)),
    haaWatch: async (on, id) => void (await commands.haaWatch(on, id)),
    onHaaWorkers: (cb) =>
      events.haaWorkersEvent.listen(({ payload }) => {
        const workers = parseHaaWorkers(payload.workers);
        if (workers) cb(payload.id, workers);
      }),
    onHaaWatchEnded: (cb) => events.haaWatchEndedEvent.listen(({ payload }) => cb(payload.id, payload.message)),
    getPlanUsage: commands.getPlanUsage,
  };
}
