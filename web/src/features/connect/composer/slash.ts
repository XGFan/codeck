import type { SlashCommand, SlashHandling } from "@/ipc/bindings";

/** The command name being typed (without the slash): the text is `/` and a name, no space or line break yet. */
export function typedCommand(text: string): string | null {
  const m = /^\/([^\s/]*)$/.exec(text);
  return m ? m[1]! : null;
}

/**
 * Commands for `prefix`, best first: the name itself, names starting with it, then a namespaced name
 * whose part after `:` starts with it, then names containing it; the list's order within each. An alias counts
 * as a name (`/cost` finds `usage`).
 */
export function matchCommands(list: SlashCommand[], prefix: string, limit = Infinity): SlashCommand[] {
  const p = prefix.toLowerCase();
  const rankName = (name: string) => {
    const n = name.toLowerCase();
    if (n === p) return 0;
    if (n.startsWith(p)) return 1;
    if (n.split(":").pop()!.startsWith(p)) return 2;
    return n.includes(p) ? 3 : -1;
  };
  const rank = (c: SlashCommand) =>
    Math.min(...[c.name, ...c.aliases].map(rankName).map((r) => (r < 0 ? Infinity : r)));
  return list
    .map((c, i) => ({ c, i, r: rank(c) }))
    .filter((x) => x.r !== Infinity)
    .sort((a, b) => a.r - b.r || a.i - b.i)
    .slice(0, limit)
    .map((x) => x.c);
}

/** The name typed at the start of `body` (`/name args`), without the slash; empty when `body` is no `/name`. */
export const typedName = (body: string) => (body.startsWith("/") ? body.slice(1).split(/\s/, 1)[0]! : "");

/**
 * The command named at the start of `body` (`/name args`), when it is one in `list`, by its name or an alias. As in
 * Claude Code, a plugin's command may be named without its plugin (`/autopilot` for `oh-my-claudecode:autopilot`)
 * when no other has that name.
 */
export function commandOf(body: string, list: SlashCommand[] | undefined): SlashCommand | null {
  const name = typedName(body);
  if (!name || !list) return null;
  const exact = list.find((c) => c.name === name) ?? list.find((c) => c.aliases.includes(name));
  if (exact) return exact;
  if (name.includes(":")) return null;
  const short = list.filter((c) => c.source === "plugin" && c.name.split(":").pop() === name);
  return short.length === 1 ? short[0]! : null;
}

/** The name typed is this command's (its name or an alias), nothing to complete. */
export const namedBy = (c: SlashCommand, name: string | null) =>
  name === c.name || (name != null && c.aliases.includes(name));

/** What sending `/name args` does here. */
export type SlashAction =
  | { kind: "send" }
  /** CoDeck's own screen, command or read-only view; `name` is the command's (not the alias typed). */
  | { kind: "native"; name: string; args: string }
  /** Not sent: `text` says why; `terminal` when the Session's terminal can run it. */
  | { kind: "blocked"; text: string; terminal: boolean };

/** Why a command with `handling` cannot be sent from here, if it cannot; `natives` are the ones CoDeck takes over. */
function refusal(c: SlashCommand, h: SlashHandling, natives: ReadonlySet<string>) {
  switch (h) {
    case "text":
      return null;
    case "native":
      return natives.has(c.name) ? null : { why: "仅桌面端支持", short: "仅桌面端", terminal: false };
    case "view":
      return natives.has(c.name) ? null : { why: "需要在终端里操作", short: "需在终端", terminal: true };
    case "terminal":
      return { why: "需要在终端里操作", short: "需在终端", terminal: true };
    case "terminalOnly":
      return { why: "只对终端有效", short: "只对终端", terminal: false };
  }
}

/**
 * What the box does with `body`: a command CoDeck takes over, one refused here (it needs the terminal, or CoDeck has no
 * screen for it yet), or text for the Session (anything else, a command not in `list` too). With arguments a command
 * may be handled otherwise (`/fast on` runs where `/fast` opens a panel).
 */
export function slashAction(
  body: string,
  list: SlashCommand[] | undefined,
  natives: ReadonlySet<string>,
  idle: boolean,
): SlashAction {
  const c = commandOf(body, list);
  if (!c) return { kind: "send" };
  const typed = typedName(body);
  const args = body.slice(1 + typed.length).trim();
  const h = args ? c.argsHandling : c.handling;
  const no = refusal(c, h, natives);
  if (no) return { kind: "blocked", text: `/${typed} ${no.why}`, terminal: no.terminal };
  // Its directory is confirmed on a card that a turn would hold up.
  if (c.name === "add-dir" && !idle) return { kind: "blocked", text: "/add-dir 等空闲时再发", terminal: false };
  return h === "native" || h === "view" ? { kind: "native", name: c.name, args } : { kind: "send" };
}

/**
 * How the list shows a command: greyed with the reason when it cannot be sent from here at all; `argsOnly` when only
 * with arguments.
 */
export function menuState(c: SlashCommand, natives: ReadonlySet<string>): { greyed: string | null; argsOnly: boolean } {
  const bare = refusal(c, c.handling, natives);
  const withArgs = refusal(c, c.argsHandling, natives);
  return { greyed: bare && withArgs ? bare.short : null, argsOnly: !!bare && !withArgs };
}

/** A path being typed: `partial` spans `start`–`end` of the text; `files` when files are offered too. */
export interface PathAt {
  partial: string;
  start: number;
  end: number;
  files: boolean;
}

/**
 * The path to complete with the caret at `caret`: the whole argument of `/add-dir <path>` (directories), or the
 * `@path` word the caret is in (files too; `@` at the start or after white space, the word up to the next white space).
 */
export function pathAt(text: string, caret: number): PathAt | null {
  const dir = /^\/add-dir +([^\n]*)$/.exec(text);
  if (dir) return { partial: dir[1]!, start: text.length - dir[1]!.length, end: text.length, files: false };
  const at = /(?:^|\s)@([^\s@]*)$/.exec(text.slice(0, caret));
  if (!at) return null;
  const rest = /^[^\s]*/.exec(text.slice(caret))![0];
  return { partial: at[1]! + rest, start: caret - at[1]!.length, end: caret + rest.length, files: true };
}

/** `text` with the path at `p` replaced by `completion`, and the caret after it (a file is followed by a space). */
export function applyPath(text: string, p: PathAt, completion: string): { text: string; caret: number } {
  const after = text.slice(p.end);
  const file = p.files && !completion.endsWith("/");
  // A file ends the word: past the space after it (added when there is none).
  const ins = file && !/^\s/.test(after) ? `${completion} ` : completion;
  return { text: text.slice(0, p.start) + ins + after, caret: p.start + completion.length + (file ? 1 : 0) };
}
