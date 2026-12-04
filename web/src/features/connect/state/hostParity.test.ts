import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import type { InMsg } from "@/ipc/protocol/ccrpc";
import { apply, initial } from "./conn";

const read = (path: string) => JSON.parse(readFileSync(new URL(`../../../../../${path}`, import.meta.url), "utf8"));

// The Host folds the same events for the iPhone (`connect/state.rs`); its result is pinned in conn-state.json.
it("folds ccrpc's events as the Host does", () => {
  const events: InMsg[] = read("crates/codeck-host/tests/fixtures/conn-events.json");
  const { fork: _fork, disconnected: _disconnected, notices, ...host } = read("ios/Tests/Fixtures/conn-state.json");
  const s = events.reduce(apply, initial("c1", "h1"));
  expect(s).toMatchObject(host);
  expect(s.notices.map((n) => n.text)).toEqual(notices.map((n: { text: string }) => n.text));
});
