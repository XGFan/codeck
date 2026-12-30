import { keepPreviousData, type QueryClient, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/ipc";
import type {
  FindRequest,
  ImageRequest,
  SearchRequest,
  SessionDetail,
  SessionQuery,
  StatsRequest,
  ToolDetailRequest,
  Transcript,
  TranscriptRequest,
} from "@/ipc/bindings";
import { MAIN_SCOPE, useUi } from "@/state/ui";
import { applyChanges } from "./transcript";

export const queryKeys = {
  appInfo: ["appInfo"] as const,
  indexStatus: ["indexStatus"] as const,
  projects: ["projects"] as const,
  sidebarProjects: ["sidebarProjects"] as const,
  sessions: (q?: SessionQuery) => (q ? (["sessions", q] as const) : (["sessions"] as const)),
  session: (id: string) => ["session", id] as const,
  /** Under the Session's key: read again with its details. */
  turnStats: (id: string, messageIds: string[]) => ["session", id, "turn", messageIds] as const,
  /** `[ "transcript", sessionId, req ]`: events invalidate by session id prefix. */
  transcript: (req: TranscriptRequest) => ["transcript", req.sessionId, req] as const,
  toolDetail: (req: ToolDetailRequest) => ["toolDetail", req.sessionId, req] as const,
  /** A tool result's image is found by its tool call: parallel calls' results share the assistant node. */
  image: (req: ImageRequest) =>
    ["image", req.sessionId, req.image.nodeId, req.image.toolUseId, req.image.ordinal, req.scope] as const,
  search: (req: SearchRequest) => ["search", req] as const,
  find: (req: FindRequest) => ["find", req.sessionId, req] as const,
  stats: (req: StatsRequest) => ["stats", req] as const,
  planUsage: ["planUsage"] as const,
  diagnostics: ["diagnostics"] as const,
  lanStatus: ["lanStatus"] as const,
  lanDevices: ["lanDevices"] as const,
  slashCommands: (cwd: string | null) => ["slashCommands", cwd] as const,
  pathCompletions: (cwd: string | null, partial: string, files: boolean) =>
    ["pathCompletions", cwd, partial, files] as const,
};

export const useAppInfo = () => useQuery({ queryKey: queryKeys.appInfo, queryFn: () => api.getAppInfo() });

/** Kept fresh by `useBackendEvents` (setQueryData on each event). */
export const useIndexStatus = () =>
  useQuery({ queryKey: queryKeys.indexStatus, queryFn: () => api.getIndexStatus(), staleTime: Infinity });

export const useProjects = () => useQuery({ queryKey: queryKeys.projects, queryFn: () => api.listProjects() });

/** The Projects in the sidebar (null before any were added); `saveSidebarProjects` replaces them. */
export const useSidebarProjects = () =>
  useQuery({ queryKey: queryKeys.sidebarProjects, queryFn: () => api.getSidebarProjects(), staleTime: Infinity });

export const useSessions = (query: SessionQuery, enabled = true) =>
  useQuery({
    queryKey: queryKeys.sessions(query),
    queryFn: () => api.listSessions(query),
    placeholderData: keepPreviousData,
    enabled,
  });

export const ALL_SESSIONS: SessionQuery = {
  projectIds: [],
  sort: "lastActive",
  descending: true,
  timeRange: null,
  drill: null,
};

/** Every Session, unfiltered, most recent first: not the list on screen, whose Project / time filter may hide some. */
export const useAllSessions = (enabled = true) => useSessions(ALL_SESSIONS, enabled);

/** The Sessions of the Project filter / stats drill in the UI store (the sidebar orders them itself). */
export function useSessionList() {
  const projectIds = useUi((s) => s.projectIds);
  const drill = useUi((s) => s.statsDrill);
  const drillRange = useUi((s) => s.statsDrillRange);
  return useSessions({ projectIds, sort: "lastActive", descending: true, timeRange: drill ? drillRange : null, drill });
}

export const useSession = <T = SessionDetail>(sessionId: string | null, select?: (data: SessionDetail) => T) =>
  useQuery({
    queryKey: queryKeys.session(sessionId ?? ""),
    queryFn: () => api.getSession(sessionId!),
    enabled: sessionId != null,
    select,
  });

export const useTurnStats = (sessionId: string, messageIds: string[]) =>
  useQuery({
    queryKey: queryKeys.turnStats(sessionId, messageIds),
    queryFn: () => api.getTurnStats(sessionId, messageIds),
  });

/**
 * A transcript left behind is dropped after this long, not the default 5 minutes: a long Session's runs to tens
 * of MB, and browsing the list with ↑ / ↓ would keep every one passed over.
 */
const TRANSCRIPT_GC_MS = 10_000;

/** What changed since the one already here; the whole Transcript when there is none, or the Host forgot it (ADR-0022). */
export async function loadTranscript(qc: QueryClient, req: TranscriptRequest): Promise<Transcript> {
  const have = qc.getQueryData<Transcript>(queryKeys.transcript(req));
  const changes = have ? await api.getTranscriptChanges(req, have.revision) : null;
  return have && changes ? applyChanges(have, changes) : api.getTranscript(req);
}

export function useTranscript<T = Transcript>(req: TranscriptRequest | null, select?: (data: Transcript) => T) {
  const qc = useQueryClient();
  return useQuery({
    queryKey: req ? queryKeys.transcript(req) : ["transcript", null],
    queryFn: () => loadTranscript(qc, req!),
    enabled: req != null,
    placeholderData: keepPreviousData,
    gcTime: TRANSCRIPT_GC_MS,
    select,
  });
}

/** Transcript of the open session using the scope / branch / hidden state from the UI store. */
export function useCurrentTranscript<T = Transcript>(select?: (data: Transcript) => T) {
  const sessionId = useUi((s) => s.sessionId);
  const branchChoices = useUi((s) => s.branchChoices);
  const includeHidden = useUi((s) => s.showHidden);
  return useTranscript(sessionId ? { sessionId, scope: MAIN_SCOPE, branchChoices, includeHidden } : null, select);
}

export const useToolDetail = (req: ToolDetailRequest | null, enabled = true) =>
  useQuery({
    queryKey: req ? queryKeys.toolDetail(req) : ["toolDetail", null],
    queryFn: () => api.getToolDetail(req!),
    enabled: enabled && req != null,
    staleTime: Infinity,
  });

export const useImage = (req: ImageRequest | null) =>
  useQuery({
    queryKey: req ? queryKeys.image(req) : ["image", null],
    queryFn: () => api.getImage(req!),
    enabled: req != null,
    staleTime: Infinity,
  });

export const useFind = (req: FindRequest | null) =>
  useQuery({
    queryKey: req ? queryKeys.find(req) : ["find", null],
    queryFn: () => api.findInSession(req!),
    enabled: req != null && req.query !== "",
    placeholderData: keepPreviousData,
  });

export const useStats = (req: StatsRequest, opts?: { enabled?: boolean; keepPrevious?: boolean }) =>
  useQuery({
    queryKey: queryKeys.stats(req),
    queryFn: () => api.getStats(req),
    placeholderData: opts?.keepPrevious === false ? undefined : keepPreviousData,
    enabled: opts?.enabled ?? true,
  });

export const useDiagnostics = () => useQuery({ queryKey: queryKeys.diagnostics, queryFn: () => api.getDiagnostics() });

/** Slash commands for a Connected Session started in `cwd`; asked again when stale (commands are files that change). */
/** Paths to complete `partial` with (`/add-dir`: directories; `@`: `files` too); the last list stays while the next loads. */
export const usePathCompletions = (cwd: string | null, partial: string, files: boolean, enabled: boolean) =>
  useQuery({
    queryKey: queryKeys.pathCompletions(cwd, partial, files),
    queryFn: () => api.completePaths(cwd, partial, files),
    staleTime: 5_000,
    placeholderData: keepPreviousData,
    enabled,
  });

/** As long as the Host keeps a directory's list: asked again after that, claude is asked again. */
export const SLASH_STALE_MS = 15_000;

/**
 * A Session's slash commands: read once Connected, and again only when the list is opened on an older one or
 * refreshed (each read may start a headless claude on the Host).
 */
export const useSlashCommands = (cwd: string | null, enabled = true) =>
  useQuery({
    queryKey: queryKeys.slashCommands(cwd),
    queryFn: () => api.listSlashCommands(cwd),
    staleTime: SLASH_STALE_MS,
    enabled,
  });
