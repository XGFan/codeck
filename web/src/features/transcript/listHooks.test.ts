import { describe, expect, it } from "vitest";
import { BOTTOM_SCROLL_PADDING, computeFocusScrollDelta, TOP_SCROLL_PADDING } from "./listHooks";

describe("computeFocusScrollDelta", () => {
  const container = { top: 52, bottom: 800 };

  it("returns 0 when the focused element is already inside the unobstructed band", () => {
    const delta = computeFocusScrollDelta(
      container,
      { top: 200, bottom: 224, width: 80, height: 24 },
      TOP_SCROLL_PADDING,
      194 + BOTTOM_SCROLL_PADDING,
    );
    expect(delta).toBe(0);
  });

  it("scrolls content up by the minimum delta when obscured behind FloatingFoot", () => {
    // Matches the 1280x800 Playwright finding: copy-button at y=743..759 behind 194px FloatingFoot (y=606..800).
    const delta = computeFocusScrollDelta(
      container,
      { top: 743, bottom: 759, width: 24, height: 16 },
      TOP_SCROLL_PADDING,
      194 + BOTTOM_SCROLL_PADDING,
    );
    // visibleBottom = 800 - (194 + 20) = 586; 759 - 586 = 173
    expect(delta).toBe(173);
  });

  it("scrolls content down by the minimum delta when overlapping the 16px top gradient fade", () => {
    const delta = computeFocusScrollDelta(
      container,
      { top: 56, bottom: 74, width: 60, height: 18 },
      TOP_SCROLL_PADDING,
      194 + BOTTOM_SCROLL_PADDING,
    );
    // visibleTop = 52 + 20 = 72; 56 - 72 = -16
    expect(delta).toBe(-16);
  });

  it("aligns the top of an oversized target only when its top is outside the visible band", () => {
    const connectH = 194;
    const bottomInset = connectH + BOTTOM_SCROLL_PADDING;
    // visible band is 72..586 (514px tall); target is 600px tall.
    expect(
      computeFocusScrollDelta(
        container,
        { top: 40, bottom: 640, width: 400, height: 600 },
        TOP_SCROLL_PADDING,
        bottomInset,
      ),
    ).toBe(-32);
    expect(
      computeFocusScrollDelta(
        container,
        { top: 600, bottom: 1200, width: 400, height: 600 },
        TOP_SCROLL_PADDING,
        bottomInset,
      ),
    ).toBe(528);
    expect(
      computeFocusScrollDelta(
        container,
        { top: 100, bottom: 700, width: 400, height: 600 },
        TOP_SCROLL_PADDING,
        bottomInset,
      ),
    ).toBe(0);
  });

  it("returns 0 for collapsed viewports or zero-sized elements", () => {
    expect(
      computeFocusScrollDelta(container, { top: 300, bottom: 300, width: 0, height: 0 }, TOP_SCROLL_PADDING, 214),
    ).toBe(0);
    expect(
      computeFocusScrollDelta({ top: 52, bottom: 200 }, { top: 100, bottom: 120, width: 40, height: 20 }, 20, 200),
    ).toBe(0);
  });
});
