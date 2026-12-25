import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useUi } from "@/state/ui";
import { numberKeyActionIndex } from "./useAnswer";

function fakeTarget({
  tagName = "BUTTON",
  isContentEditable = false,
  ancestors = [],
}: {
  tagName?: string;
  isContentEditable?: boolean;
  ancestors?: string[];
} = {}): EventTarget {
  return {
    tagName,
    isContentEditable,
    closest: (selector: string) => (ancestors.includes(selector) ? ({} as Element) : null),
  } as unknown as EventTarget;
}

function fakeKeyEvent(
  key: string,
  target: EventTarget | null,
  mods: Partial<Pick<KeyboardEvent, "metaKey" | "ctrlKey" | "altKey" | "isComposing" | "keyCode">> = {},
): KeyboardEvent {
  return {
    key,
    target,
    metaKey: false,
    ctrlKey: false,
    altKey: false,
    isComposing: false,
    keyCode: 0,
    ...mods,
  } as unknown as KeyboardEvent;
}

beforeEach(() => {
  vi.stubGlobal("document", { querySelector: vi.fn(() => null) });
  useUi.setState({
    singleKeyShortcuts: true,
    searchOpen: false,
    statsOpen: false,
    settingsOpen: false,
    newSessionOpen: false,
    addProjectOpen: false,
    renaming: null,
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("numberKeyActionIndex", () => {
  it("resolves 1..N when singleKeyShortcuts is on and focus is inside [data-connect-requests]", () => {
    const insideRequests = fakeTarget({ ancestors: ["[data-connect-requests]", "[data-connect-panel]"] });
    expect(numberKeyActionIndex(fakeKeyEvent("1", insideRequests), 3)).toBe(0);
    expect(numberKeyActionIndex(fakeKeyEvent("3", insideRequests), 3)).toBe(2);
    expect(numberKeyActionIndex(fakeKeyEvent("4", insideRequests), 3)).toBeNull();
    expect(numberKeyActionIndex(fakeKeyEvent("0", insideRequests), 3)).toBeNull();
  });

  it("ignores presses from composer controls inside [data-connect-panel] outside [data-connect-requests]", () => {
    const composerButton = fakeTarget({ ancestors: ["[data-connect-panel]"] });
    expect(numberKeyActionIndex(fakeKeyEvent("1", composerButton), 3)).toBeNull();
  });

  it("ignores presses when singleKeyShortcuts is disabled", () => {
    useUi.setState({ singleKeyShortcuts: false });
    const insideRequests = fakeTarget({ ancestors: ["[data-connect-requests]"] });
    expect(numberKeyActionIndex(fakeKeyEvent("1", insideRequests), 3)).toBeNull();
  });

  it("ignores presses inside editable fields, agent tables, overlays, popups, or with modifiers", () => {
    const inputInRequests = fakeTarget({ tagName: "INPUT", ancestors: ["[data-connect-requests]"] });
    expect(numberKeyActionIndex(fakeKeyEvent("1", inputInRequests), 3)).toBeNull();

    const agentTableBtn = fakeTarget({ ancestors: ["[data-connect-requests]", "[data-agent-table]"] });
    expect(numberKeyActionIndex(fakeKeyEvent("1", agentTableBtn), 3)).toBeNull();

    const insideRequests = fakeTarget({ ancestors: ["[data-connect-requests]"] });
    expect(numberKeyActionIndex(fakeKeyEvent("1", insideRequests, { metaKey: true }), 3)).toBeNull();
    expect(numberKeyActionIndex(fakeKeyEvent("1", insideRequests, { isComposing: true }), 3)).toBeNull();

    useUi.setState({ settingsOpen: true });
    expect(numberKeyActionIndex(fakeKeyEvent("1", insideRequests), 3)).toBeNull();

    useUi.setState({ settingsOpen: false });
    vi.stubGlobal("document", { querySelector: vi.fn(() => ({})) });
    expect(numberKeyActionIndex(fakeKeyEvent("1", insideRequests), 3)).toBeNull();
  });
});
