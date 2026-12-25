import { describe, expect, it } from "vitest";
import { effortLabel, estimatedWindow, modelFamily } from "./Model";

describe("模型与思考等级的显示", () => {
  it("xhigh reads Extra; the family reads the id, else the name", () => {
    expect(effortLabel("xhigh")).toBe("Extra");
    expect(effortLabel("low")).toBe("Low");
    expect(effortLabel("auto")).toBe("Auto");
    expect(modelFamily({ id: "claude-opus-4-7", name: "Opus 4.7" })).toBe("opus");
    expect(modelFamily({ id: null, name: "Fable 5.1" })).toBe("fable");
    expect(modelFamily({ id: null, name: "deepseek-flash" })).toBeNull();
    expect(modelFamily(null)).toBeNull();
  });

  it("the capacity before claude reports it: 1M since 4.6, else 200K", () => {
    const of = (id: string | null, name = "") => estimatedWindow({ id, name });
    for (const id of ["claude-opus-5-6", "claude-fable-5", "claude-opus-4-6", "claude-sonnet-4-5[1m]"])
      expect(of(id), id).toBe(1_000_000);
    for (const id of ["claude-sonnet-4-5-20250929", "claude-haiku-4-5", "claude-opus-4-20250514", "gateway"])
      expect(of(id), id).toBe(200_000);
    expect(of(null, "Opus 5.6")).toBe(1_000_000);
    expect(of(null, "Haiku 4.5")).toBe(200_000);
    expect(of(null, "Opus")).toBe(1_000_000);
    expect(estimatedWindow(null)).toBe(200_000);
  });
});
