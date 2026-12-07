"""Generate independent, synthetic CoDeck logs shaped like real data.

python3 -I scripts/perf/make-search-fixture.py "$(mktemp -d /tmp/codeck-perf.XXXXXX)/data" 2290

File sizes follow the quantiles of a real data root (P50 0.7 MB, P90 6 MB, P99 26 MB, one 139 MB
file), most of each file being tool output, which is not indexed. The indexed text follows the
aggregates `fts-stats.py` printed for a real index of 2290 Sessions (7.9 GB of logs):

    role        docs   with Han   Han chars per such doc (median / mean)   bytes
    user         16k        84%    14 /  49                                  9 MB
    assistant    91k        53%    42 / 115                                 54 MB
    tool input  322k        19%    44 / 149                                228 MB
    301k distinct pairs of adjacent Han characters; 测试 in 3.4% of docs, 部署 in 1.6%, 性能 in 0.12%

Words are made up from 2500 Han characters and lowercase letters, never taken from real text.
"""
from bisect import bisect
from itertools import accumulate
import json
import math
import os
from pathlib import Path
import random
import re
import sys

# Text per role: share of docs with Han, Han characters (log-normal by median and mean), ASCII bytes.
ROLES = {
    "user": {"han": 0.835, "han_chars": (14, 49), "ascii": (60, 330)},
    "assistant": {"han": 0.529, "han_chars": (42, 115), "ascii": (150, 410)},
    "tool": {"han": 0.193, "han_chars": (44, 149), "ascii": (120, 620)},
}
# Of the docs with Han: how often each query word appears (its share of all docs / 29% with Han).
TERMS = {"测试": 0.119, "部署": 0.056, "性能": 0.0041}
TOOL_INPUT_CAP = 16 * 1024


def size_at(q):
    if q < .5:
        return .08 + .62 * (q / .5) ** 2
    if q < .9:
        return .7 + 5.3 * ((q - .5) / .4) ** 2
    if q < .99:
        return 6 + 20 * ((q - .9) / .09) ** 2
    return 26 + 78 * ((q - .99) / .01) ** 2


def lognormal(rng, median, mean):
    sigma = math.sqrt(2 * math.log(mean / median))
    return max(1, int(rng.lognormvariate(math.log(median), sigma)))


class Text:
    def __init__(self, rng):
        self.rng = rng
        chars = [chr(0x4E00 + i) for i in rng.sample(range(0x5000), 2500)]
        char_cum = list(accumulate(1 / (r + 1) for r in range(len(chars))))
        words = []
        for _ in range(12000):
            n = rng.choice((1, 2, 2, 2, 3, 3, 4))
            words.append("".join(rng.choices(chars, cum_weights=char_cum, k=n)))
        self.han_words = words
        self.han_cum = list(accumulate(1 / (r + 1) ** 1.05 for r in range(len(words))))
        letters = "abcdefghijklmnopqrstuvwxyz"
        self.ascii_words = ["".join(rng.choices(letters, k=rng.randint(2, 10))) for _ in range(5000)]
        self.ascii_cum = list(accumulate(1 / (r + 1) for r in range(len(self.ascii_words))))

    def han(self, n):
        out, count = [], 0
        while count < n:
            w = self.han_words[bisect(self.han_cum, self.rng.random() * self.han_cum[-1])]
            out.append(w)
            count += len(w)
            if self.rng.random() < 0.12:
                out.append(self.rng.choice("，。、；："))
        return "".join(out)

    def ascii(self, n):
        out, size = [], 0
        while size < n:
            w = self.ascii_words[bisect(self.ascii_cum, self.rng.random() * self.ascii_cum[-1])]
            out.append(w)
            size += len(w) + 1
        return " ".join(out)

    def doc(self, role, extra=""):
        p = ROLES[role]
        parts = [self.ascii(lognormal(self.rng, *p["ascii"]))]
        if self.rng.random() < 0.05:
            parts.append("error")
        if self.rng.random() < p["han"]:
            han = self.han(lognormal(self.rng, *p["han_chars"]))
            for term, share in TERMS.items():
                if self.rng.random() < share:
                    cut = self.rng.randrange(len(han) + 1)
                    han = han[:cut] + term + han[cut:]
            parts.insert(self.rng.randrange(len(parts) + 1), han)
        if extra:
            parts.append(extra)
        return " ".join(parts)


def write_session(root, i, n, target, text, hay):
    sid = f"10000000-ef01-4f01-81aa-{i:012x}"
    cwd = f"/synthetic/search/project-{i % 36}"
    directory = root / "projects" / cwd.replace("/", "-")
    directory.mkdir(parents=True, exist_ok=True)
    timestamp = f"2026-12-{1 + i // 1440:02}T{i // 60 % 24:02}:{i % 60:02}:00Z"
    rng = text.rng
    serial, prev = 0, None
    with (directory / f"{sid}.jsonl").open("wb", buffering=256 * 1024) as f:
        def row(tag, message):
            nonlocal serial, prev
            uuid = f"{sid}-{serial}"
            serial += 1
            entry = {
                "type": tag, "uuid": uuid, "parentUuid": prev, "sessionId": sid,
                "cwd": cwd, "timestamp": timestamp, "message": {"role": tag, **message},
            }
            f.write(json.dumps(entry, ensure_ascii=False, separators=(",", ":")).encode() + b"\n")
            prev = uuid

        # About 24 KB of log per tool call; one prompt per 20 tool calls; narration before 28% of them.
        tools = max(3, target // 24_000)
        turns = max(1, round(tools * 0.05))
        done = 0
        for t in range(turns):
            marker = "firstindexfixture" if i in (0, n - 1) and t == 0 else ""
            row("user", {"content": text.doc("user", marker)})
            for j in range(tools * (t + 1) // turns - tools * t // turns):
                if rng.random() < 0.28:
                    narration = text.doc("assistant", "flamegraph" if i % 173 == 0 and done == 0 else "")
                    row("assistant", {"id": f"{sid}-n{done}", "model": "claude-sonnet-4-6",
                                      "content": [{"type": "text", "text": narration}]})
                tool = f"{sid}-t{done}"
                row("assistant", {"id": f"{sid}-tool{done}", "model": "claude-sonnet-4-6", "content": [{
                    "type": "tool_use", "name": "Bash", "id": tool,
                    "input": {"command": text.doc("tool")[:TOOL_INPUT_CAP]},
                }]})
                # Tool output brings the file to its size; it is not indexed.
                left = max(0, (target - f.tell()) // (tools - done) - 550)
                output = (hay * (left // len(hay) + 1))[:left].decode()
                row("user", {"content": [{"type": "tool_result", "tool_use_id": tool, "content": output}]})
                done += 1
            row("assistant", {"id": f"{sid}-m{t}", "model": "claude-sonnet-4-6",
                              "content": [{"type": "text", "text": text.doc("assistant")}]})


PROTECTED = [".claude", ".codex", ".pi/agent", ".gemini/antigravity-cli", ".haa"]


def main(root, n):
    if not re.fullmatch(r"codeck-perf\.[a-zA-Z0-9]+", root.parent.name) or not 2 <= n <= 10_000:
        raise SystemExit("Use a new child of a codeck-perf.XXXXXX scratch directory and 2–10000 sessions.")
    parent = root.parent.resolve(strict=True)
    config = [os.environ["CLAUDE_CONFIG_DIR"]] if os.environ.get("CLAUDE_CONFIG_DIR") else []
    for p in [Path.home() / p for p in PROTECTED] + [Path(c) for c in config]:
        p = p.resolve()
        if parent == p or p in parent.parents:
            raise SystemExit(f"{parent} is inside the read-only data in {p}.")
    root.mkdir(mode=0o700)
    rng = random.Random(7)
    sizes = [int(size_at(i / (n - 1)) * 1_000_000) for i in range(n)]
    sizes[-1] = 139_000_000
    rng.shuffle(sizes)
    hay = (" ".join(
        "".join(rng.choices("abcdefghijklmnopqrstuvwxyz0123456789", k=12)) for _ in range(190)
    ) + " ").encode()
    text = Text(rng)
    for i, target in enumerate(sizes):
        write_session(root, i, n, target, text, hay)
    (root / "BENCH_SYNTHETIC_V1").write_text(str(n))
    print(f"{n} files, {sum(sizes) / 1e9:.2f} GB nominal")


if __name__ == "__main__":
    main(Path(sys.argv[1]), int(sys.argv[2]))
