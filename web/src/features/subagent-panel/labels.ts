import type { SubagentRun } from "@/ipc/bindings";

export const crumbLabel = (run: SubagentRun | undefined, id: string) =>
  run ? [run.agentType ?? run.name, run.description].filter(Boolean).join(" · ") || id : id;

export const workerLabel = (name: string | null | undefined) => (name ? `haa Worker · ${name}` : "haa Worker");
