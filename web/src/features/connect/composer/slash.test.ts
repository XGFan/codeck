import { describe, expect, it } from "vitest";
import type { SlashCommand } from "@/ipc/bindings";
import { applyPath, commandOf, matchCommands, menuState, pathAt, slashAction, typedCommand } from "./slash";

const cmd = (
  name: string,
  source: SlashCommand["source"] = "builtin",
  more: Partial<SlashCommand> = {},
): SlashCommand => ({
  name,
  description: null,
  argumentHint: null,
  aliases: [],
  source,
  handling: "text",
  // As the Host has it: taken with arguments as without, unless said otherwise.
  argsHandling: more.handling ?? "text",
  interactive: false,
  ...more,
});
const LIST = [
  cmd("clear"),
  cmd("compact"),
  cmd("cost"),
  cmd("changelog", "builtin", { aliases: ["release-notes"], handling: "terminal", interactive: true }),
  cmd("release", "project"),
  cmd("kit:review", "plugin"),
  cmd("review"),
  cmd("omc:autopilot", "plugin"),
  cmd("omc:plan", "plugin"),
  cmd("other:plan", "plugin"),
  cmd("web:test", "project"),
];

describe("typedCommand", () => {
  it("is the name while only `/name` is typed", () => {
    expect(typedCommand("/")).toBe("");
    expect(typedCommand("/co")).toBe("co");
    expect(typedCommand("/kit:re")).toBe("kit:re");
    expect(typedCommand("/compact now")).toBeNull();
    expect(typedCommand("/co\nx")).toBeNull();
    expect(typedCommand("/Users/me")).toBeNull();
    expect(typedCommand("hi /co")).toBeNull();
  });
});

describe("matchCommands", () => {
  it("ranks prefix, then namespaced part, then substring matches", () => {
    expect(matchCommands(LIST, "re").map((c) => c.name)).toEqual(["changelog", "release", "review", "kit:review"]);
    expect(matchCommands(LIST, "view").map((c) => c.name)).toEqual(["kit:review", "review"]);
    expect(matchCommands(LIST, "CO").map((c) => c.name)).toEqual(["compact", "cost"]);
    expect(matchCommands(LIST, "", 2).map((c) => c.name)).toEqual(["clear", "compact"]);
    expect(matchCommands(LIST, "release").map((c) => c.name)).toEqual(["release", "changelog"]);
  });
});

describe("commandOf", () => {
  it("is a command by its full name, or a plugin's by the name after its `:` when no other has it", () => {
    expect(commandOf("/review the PR", LIST)?.name).toBe("review");
    expect(commandOf("/kit:review", LIST)?.name).toBe("kit:review");
    expect(commandOf("/autopilot build it", LIST)?.name).toBe("omc:autopilot");
    // Two plugins have `plan`: neither.
    expect(commandOf("/plan", LIST)).toBeNull();
    expect(commandOf("/kit:autopilot", LIST)).toBeNull();
    expect(commandOf("/auto", LIST)).toBeNull();
    // Only a plugin's: a project command in a folder keeps its full name.
    expect(commandOf("/test", LIST)).toBeNull();
    expect(commandOf("autopilot", LIST)).toBeNull();
  });
});

describe("aliases", () => {
  const list = [cmd("usage", "builtin", { aliases: ["cost", "stats"] }), cmd("compact")];
  it("find and name a command as its name does", () => {
    expect(matchCommands(list, "cos").map((c) => c.name)).toEqual(["usage"]);
    expect(matchCommands(list, "co").map((c) => c.name)).toEqual(["usage", "compact"]);
    expect(commandOf("/stats", list)?.name).toBe("usage");
  });

  it("keeps the changelog in the terminal: exact names beat aliases, which beat short plugin names", () => {
    const commands = [...LIST, cmd("kit:release-notes", "plugin")];
    const natives = new Set<string>();
    for (const name of ["changelog", "release-notes"]) {
      const first = matchCommands(commands, name)[0]!;
      expect(first.name).toBe("changelog");
      expect(menuState(first, natives)).toEqual({ greyed: "需在终端", argsOnly: false });
      for (const idle of [true, false]) {
        expect(slashAction("/" + name + " query", commands, natives, idle)).toEqual({
          kind: "blocked",
          text: "/" + name + " 需要在终端里操作",
          terminal: true,
        });
      }
    }
    const shadowed = [...commands, cmd("release-notes", "project")];
    expect(slashAction("/release-notes", shadowed, natives, true)).toEqual({ kind: "send" });
    expect(slashAction("/changelog", shadowed, natives, true)).toMatchObject({ kind: "blocked", terminal: true });
    expect(slashAction("/kit:release-notes", commands, natives, true)).toEqual({ kind: "send" });
  });
});

describe("slashAction / menuState", () => {
  const natives = new Set(["model", "rewind"]);
  const list = [
    cmd("model", "builtin", { handling: "native" }),
    cmd("rewind", "builtin", { aliases: ["undo"], handling: "native" }),
    cmd("usage", "builtin", { handling: "native" }),
    cmd("config", "builtin", { handling: "terminal" }),
    cmd("skills", "builtin", { handling: "view" }),
    cmd("theme", "builtin", { handling: "terminalOnly" }),
    cmd("fast", "builtin", { handling: "terminal", argsHandling: "text" }),
    cmd("add-dir"),
    cmd("compact"),
  ];
  const act = (body: string, idle = true) => slashAction(body, list, natives, idle);

  it("CoDeck takes over its commands, by an alias too, with the arguments", () => {
    expect(act("/model opus")).toEqual({ kind: "native", name: "model", args: "opus" });
    expect(act("/undo")).toEqual({ kind: "native", name: "rewind", args: "" });
  });

  it("refuses what needs the terminal, and what CoDeck has no screen for here", () => {
    expect(act("/config")).toEqual({ kind: "blocked", text: "/config 需要在终端里操作", terminal: true });
    expect(act("/skills")).toEqual({ kind: "blocked", text: "/skills 需要在终端里操作", terminal: true });
    // A view CoDeck has here is its own.
    expect(slashAction("/skills", list, new Set(["skills"]), true)).toEqual({
      kind: "native",
      name: "skills",
      args: "",
    });
    expect(act("/theme")).toEqual({ kind: "blocked", text: "/theme 只对终端有效", terminal: false });
    expect(act("/usage")).toEqual({ kind: "blocked", text: "/usage 仅桌面端支持", terminal: false });
  });

  it("with arguments a command may be sent where it alone is refused", () => {
    expect(act("/fast")).toMatchObject({ kind: "blocked", terminal: true });
    expect(act("/fast on")).toEqual({ kind: "send" });
  });

  it("sends the rest; /add-dir only while idle", () => {
    expect(act("/compact", false)).toEqual({ kind: "send" });
    expect(act("/unknown")).toEqual({ kind: "send" });
    expect(act("hello")).toEqual({ kind: "send" });
    expect(act("/add-dir ../x")).toEqual({ kind: "send" });
    expect(act("/add-dir ../x", false)).toEqual({ kind: "blocked", text: "/add-dir 等空闲时再发", terminal: false });
  });

  it("the list greys what cannot be sent at all, and notes what needs arguments", () => {
    const state = (name: string) =>
      menuState(
        list.find((c) => c.name === name)!,
        natives,
      );
    expect(state("config")).toEqual({ greyed: "需在终端", argsOnly: false });
    expect(state("theme")).toEqual({ greyed: "只对终端", argsOnly: false });
    expect(state("usage")).toEqual({ greyed: "仅桌面端", argsOnly: false });
    expect(state("fast")).toEqual({ greyed: null, argsOnly: true });
    expect(state("model")).toEqual({ greyed: null, argsOnly: false });
  });
});

describe("pathAt / applyPath", () => {
  it("/add-dir completes its whole argument, directories only", () => {
    expect(pathAt("/add-dir ../in", 3)).toEqual({ partial: "../in", start: 9, end: 14, files: false });
    expect(pathAt("/add-dir", 8)).toBeNull();
  });

  it("@ completes the word the caret is in, files too", () => {
    const t = "看看 @src/ma 和 @docs";
    expect(pathAt(t, 10)).toEqual({ partial: "src/ma", start: 4, end: 10, files: true });
    // Caret inside the word: the word up to its end.
    expect(pathAt(t, 7)).toEqual({ partial: "src/ma", start: 4, end: 10, files: true });
    expect(pathAt("@", 1)).toEqual({ partial: "", start: 1, end: 1, files: true });
    // Not after a letter (an email), not past a space.
    expect(pathAt("me@host", 7)).toBeNull();
    expect(pathAt("@src next", 9)).toBeNull();
  });

  it("a file is followed by a space, a directory is not; the caret goes after it", () => {
    const p = pathAt("看 @src/ma 吧", 9)!;
    expect(applyPath("看 @src/ma 吧", p, "src/main.rs")).toEqual({ text: "看 @src/main.rs 吧", caret: 15 });
    const q = pathAt("看 @sr", 5)!;
    expect(applyPath("看 @sr", q, "src/")).toEqual({ text: "看 @src/", caret: 7 });
    expect(applyPath("看 @sr", q, "src/a.rs")).toEqual({ text: "看 @src/a.rs ", caret: 12 });
    const d = pathAt("/add-dir ap", 11)!;
    expect(applyPath("/add-dir ap", d, "apps/")).toEqual({ text: "/add-dir apps/", caret: 14 });
  });
});
