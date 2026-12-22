import { describe, expect, it } from "vitest";
import type { SlashCommand } from "@/ipc/bindings";
import { fromClaude, pluginChanges } from "./reload";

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

describe("pluginChanges", () => {
  it("nothing changed, or only what is not a plugin's", () => {
    expect(pluginChanges(BASE, [...BASE])).toBeNull();
    expect(pluginChanges(BASE, [...BASE, cmd("new-builtin", "builtin")])).toBeNull();
    // A skill renamed: claude sees it by itself.
    expect(pluginChanges(BASE, [BASE[0]!, cmd("welcome", "project", "Say hi"), BASE[2]!])).toBeNull();
  });

  it("a plugin's command added, removed, described otherwise or replaced", () => {
    expect(pluginChanges(BASE, [...BASE, cmd("tidy", "user"), cmd("kit:fmt", "plugin")])).toEqual(["kit:fmt"]);
    expect(pluginChanges(BASE, [BASE[0]!, BASE[1]!])).toEqual(["kit:review"]);
    expect(pluginChanges(BASE, [BASE[0]!, BASE[1]!, cmd("kit:review", "plugin", "Review")])).toEqual(["kit:review"]);
    // Replaced by a Project's command of that name, described the same.
    expect(pluginChanges(BASE, [BASE[0]!, BASE[1]!, cmd("kit:review", "project")])).toEqual(["kit:review"]);
  });
});

describe("fromClaude", () => {
  it("only a list with claude's own commands", () => {
    expect(fromClaude(BASE)).toBe(true);
    expect(fromClaude([cmd("model", "builtin")])).toBe(false);
  });
});
