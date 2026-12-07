import { describe, expect, it } from "vitest";
import type { SlashCommand } from "@/ipc/bindings";
import { fromClaude, slashChanges } from "./reload";

const cmd = (name: string, source: SlashCommand["source"], description: string | null = null): SlashCommand => ({
  name,
  description,
  argumentHint: null,
  aliases: [],
  source,
  handling: "text",
  argsHandling: "text",
  interactive: false,
});
const BASE = [cmd("compact", "builtin"), cmd("greet", "project", "Say hi"), cmd("kit:review", "plugin")];

describe("slashChanges", () => {
  it("nothing changed, or only the built-in commands", () => {
    expect(slashChanges(BASE, [...BASE])).toBeNull();
    expect(slashChanges(BASE, [...BASE, cmd("new-builtin", "builtin")])).toBeNull();
  });

  it("a command added, removed or described otherwise", () => {
    expect(slashChanges(BASE, [...BASE, cmd("tidy", "user")])).toEqual({ names: ["tidy"], plugins: false });
    expect(slashChanges(BASE, [BASE[0]!, BASE[2]!])).toEqual({ names: ["greet"], plugins: false });
    expect(slashChanges(BASE, [BASE[0]!, cmd("greet", "project", "Say hello"), BASE[2]!])).toEqual({
      names: ["greet"],
      plugins: false,
    });
  });

  it("a plugin's change takes a plugin reload too", () => {
    expect(slashChanges(BASE, [BASE[0]!, BASE[1]!])).toEqual({ names: ["kit:review"], plugins: true });
    // Replaced by a Project's command of that name, described the same.
    expect(slashChanges(BASE, [BASE[0]!, BASE[1]!, cmd("kit:review", "project")])).toEqual({
      names: ["kit:review"],
      plugins: true,
    });
  });
});

describe("fromClaude", () => {
  it("only a list with claude's own commands", () => {
    expect(fromClaude(BASE)).toBe(true);
    expect(fromClaude([cmd("model", "builtin")])).toBe(false);
  });
});
