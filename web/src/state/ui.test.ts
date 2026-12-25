import { afterEach, describe, expect, it, vi } from "vitest";

const KEY = "codeck.singleKeyShortcuts";

function makeStorage(initial: Record<string, string> = {}) {
  const map = new Map<string, string>(Object.entries(initial));
  return {
    getItem: vi.fn((k: string) => map.get(k) ?? null),
    setItem: vi.fn((k: string, v: string) => {
      map.set(k, v);
    }),
    removeItem: vi.fn((k: string) => {
      map.delete(k);
    }),
    clear: vi.fn(() => map.clear()),
    key: vi.fn(() => null),
    get length() {
      return map.size;
    },
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe("useUi singleKeyShortcuts persistence", () => {
  it("defaults to true and persists updates under codeck.singleKeyShortcuts", async () => {
    const storage = makeStorage();
    vi.stubGlobal("localStorage", storage);
    const { useUi } = await import("./ui");

    expect(useUi.getState().singleKeyShortcuts).toBe(true);

    useUi.getState().setSingleKeyShortcuts(false);
    expect(useUi.getState().singleKeyShortcuts).toBe(false);
    expect(storage.setItem).toHaveBeenLastCalledWith(KEY, JSON.stringify({ on: false }));

    useUi.getState().setSingleKeyShortcuts(true);
    expect(useUi.getState().singleKeyShortcuts).toBe(true);
    expect(storage.setItem).toHaveBeenLastCalledWith(KEY, JSON.stringify({ on: true }));
  });

  it("hydrates false from persisted localStorage on reload", async () => {
    const storage = makeStorage({ [KEY]: JSON.stringify({ on: false }) });
    vi.stubGlobal("localStorage", storage);
    const { useUi } = await import("./ui");

    expect(useUi.getState().singleKeyShortcuts).toBe(false);
  });

  it("falls back to true on corrupted JSON and still updates in-memory when storage throws", async () => {
    const throwingStorage = {
      getItem: vi.fn(() => "{not valid json"),
      setItem: vi.fn(() => {
        throw new Error("QuotaExceededError");
      }),
    };
    vi.stubGlobal("localStorage", throwingStorage);
    const { useUi } = await import("./ui");

    expect(useUi.getState().singleKeyShortcuts).toBe(true);
    expect(() => useUi.getState().setSingleKeyShortcuts(false)).not.toThrow();
    expect(useUi.getState().singleKeyShortcuts).toBe(false);
  });
});
