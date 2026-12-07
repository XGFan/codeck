import { create } from "zustand";

/**
 * The built-in commands CoDeck takes over (by their names; `slash.ts` resolves the aliases): its own screens and
 * commands, and read-only views of the terminal's panels (`VIEWS`, `SlashView`).
 */
export const VIEWS = ["status", "hooks", "permissions", "skills"];
const NATIVE = [
  "help",
  "usage",
  "tasks",
  "resume",
  "model",
  "effort",
  "plan",
  "rename",
  "exit",
  "rewind",
  "export",
  ...VIEWS,
];

/**
 * The ones taken over here: the web the Host serves has no statistics (`usage`, a local method), so it is refused
 * there as other desktop-only features are.
 */
export const NATIVE_HERE: ReadonlySet<string> = new Set(
  import.meta.env.VITE_IPC === "remote" ? NATIVE.filter((n) => n !== "usage") : NATIVE,
);

/** A menu or popover a command opens. */
export type Opening = "model" | "tasks" | "close";

/**
 * A command's ask to open a menu or popover of one Connection (`/model`, `/tasks`, `/exit`): the component that has
 * it opens it and takes the ask.
 */
export const useOpening = create<{
  opening: { conn: string; what: Opening } | null;
  open: (conn: string, what: Opening) => void;
  take: () => void;
}>((set) => ({
  opening: null,
  open: (conn, what) => set({ opening: { conn, what } }),
  take: () => set({ opening: null }),
}));

/** Whether `what` of `conn` was asked for. */
export const useOpened = (conn: string, what: Opening) =>
  useOpening((s) => s.opening?.conn === conn && s.opening.what === what);
