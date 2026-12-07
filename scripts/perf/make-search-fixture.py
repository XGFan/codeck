"""Generate independent, synthetic CoDeck logs with a large tool-output tail."""
import json
from pathlib import Path
import random
import re
import sys


def size_at(q):
    if q < .5:
        return .08 + .62 * (q / .5) ** 2
    if q < .9:
        return .7 + 5.3 * ((q - .5) / .4) ** 2
    if q < .99:
        return 6 + 20 * ((q - .9) / .09) ** 2
    return 26 + 78 * ((q - .99) / .01) ** 2


def write_session(root, i, n, target, hay):
    sid = f"10000000-ef01-4f01-81aa-{i:012x}"
    cwd = f"/synthetic/search/project-{i % 36}"
    directory = root / "projects" / cwd.replace("/", "-")
    directory.mkdir(parents=True, exist_ok=True)
    timestamp = f"2026-12-{1 + i // 1440:02}T{i // 60 % 24:02}:{i % 60:02}:00Z"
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

        prompts = [
            "请检查并运行测试，记录结果", "修改后请做增量验证", "验证依赖，保留原配置",
            "创建测试数据和摘要", "解释这次变更", "修复错误并提交结果", "检查结构和报告",
        ]
        for j in range(14 if target < 6_000_000 else 37):
            k = (i + j) % len(prompts)
            prompt = prompts[k]
            if i in (0, n - 1) and j == 0:
                prompt += " firstindexfixture"
            row("user", {"content": prompt})
            body = (hay[17 * j:17 * j + 600] + hay[23 * k:23 * k + 500]).decode()
            prefix = "error " if k in (0, 1, 2, 3) else "pass "
            if i % 173 == 0 and j == 0:
                prefix += "flamegraph "
            if k in (3, 4):
                prefix += "前端联调测试、部署检查。 "
            row("assistant", {
                "id": f"{sid}-m{j}", "model": "claude-sonnet-4-6",
                "content": [{"type": "text", "text": prefix + body}],
            })
        # These tool results must pass the log parser, but do not belong in FTS.
        tools = max(3, min(80, target // 130_000))
        for j in range(tools):
            tool = f"{sid}-t{j}"
            row("assistant", {"id": f"{sid}-tool{j}", "model": "claude-sonnet-4-6", "content": [{
                "type": "tool_use", "name": "Read", "id": tool,
                "input": {"file_path": f"/synthetic/docs/{j}.md"},
            }]})
            left = max(0, (target - f.tell()) // (tools - j) - 550)
            output = (hay * (left // len(hay) + 1))[:left].decode()
            row("user", {"content": [{"type": "tool_result", "tool_use_id": tool, "content": output}]})


def main(root, n):
    if not re.fullmatch(r"codeck-perf\.[a-zA-Z0-9]+", root.parent.name) or not 2 <= n <= 10_000:
        raise SystemExit("Use a new child of a codeck-perf.XXXXXX scratch directory and 2–10000 sessions.")
    root.mkdir(mode=0o700)
    rng = random.Random(7)
    sizes = [int(size_at(i / (n - 1)) * 1_000_000) for i in range(n)]
    sizes[-1] = 139_000_000
    rng.shuffle(sizes)
    hay = (" ".join(
        "".join(rng.choices("abcdefghijklmnopqrstuvwxyz0123456789", k=12)) for _ in range(190)
    ) + " ").encode()
    for i, target in enumerate(sizes):
        write_session(root, i, n, target, hay)
    (root / "BENCH_SYNTHETIC_V1").write_text(str(n))
    print(f"{n} files, {sum(sizes) / 1e9:.2f} GB nominal")


if __name__ == "__main__":
    main(Path(sys.argv[1]), int(sys.argv[2]))
