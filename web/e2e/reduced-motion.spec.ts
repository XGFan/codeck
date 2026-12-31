import { expect, test } from "@playwright/test";

const RICH_ID = "7f3a9c10-0001-4000-8000-000000000001";

test("prefers-reduced-motion: reduce 时全局停用 animate-spin 及既有动效，默认偏好下保持旋转", async ({ page }) => {
  await page.addInitScript(() => {
    Object.assign(window, { webkit: { messageHandlers: { codeck: { postMessage: () => {} } } } });
  });
  await page.goto(`/transcript.html?sessionId=${RICH_ID}`);
  await expect(page.getByTestId("prompt-meta").first()).toBeVisible();

  await page.evaluate(() => window.codeckPage!.setConnect({ connected: true, busy: true, progress: "运行 pnpm test" }));
  const progress = page.getByTestId("transcript").getByTestId("progress");
  await expect(progress).toBeVisible();

  const spinner = progress.locator(".animate-spin");
  const shimmer = progress.locator(".shimmer-text");
  await expect(spinner).toBeVisible();
  await expect(shimmer).toBeVisible();

  // Under prefers-reduced-motion: no-preference, Tailwind's default 1s linear infinite spin and shimmer run.
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const defaultSpinner = await spinner.evaluate((el) => {
    const cs = getComputedStyle(el);
    return {
      animationName: cs.animationName,
      animationDuration: cs.animationDuration,
      animationTimingFunction: cs.animationTimingFunction,
      animationIterationCount: cs.animationIterationCount,
    };
  });
  expect(defaultSpinner).toEqual({
    animationName: "spin",
    animationDuration: "1s",
    animationTimingFunction: "linear",
    animationIterationCount: "infinite",
  });
  expect(await shimmer.evaluate((el) => getComputedStyle(el).animationName)).toBe("shimmer-text");

  // Under prefers-reduced-motion: reduce, .animate-spin and all existing reduced-motion classes stop.
  await page.emulateMedia({ reducedMotion: "reduce" });
  expect(await spinner.evaluate((el) => getComputedStyle(el).animationName)).toBe("none");
  expect(await shimmer.evaluate((el) => getComputedStyle(el).animationName)).toBe("none");

  const existingClasses = ["pending-in", "typing-dot", "prompt-arrive", "prompt-arrive-meta", "fade-in"];
  const reducedAnimations = await page.evaluate((classes) => {
    return Object.fromEntries(
      classes.map((cls) => {
        const probe = document.createElement("span");
        probe.className = cls;
        document.body.appendChild(probe);
        const name = getComputedStyle(probe).animationName;
        probe.remove();
        return [cls, name];
      }),
    );
  }, existingClasses);
  for (const cls of existingClasses) {
    expect(reducedAnimations[cls], `.${cls} should have animation-name: none under reduced motion`).toBe("none");
  }

  // Restoring no-preference resumes the spinner animation.
  await page.emulateMedia({ reducedMotion: "no-preference" });
  expect(await spinner.evaluate((el) => getComputedStyle(el).animationName)).toBe("spin");
});
