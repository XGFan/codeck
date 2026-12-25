#!/usr/bin/env python3
"""What this machine's use of CoDeck says about the installed Claude Code: step 1 of docs/adapt-claude.md.

  scripts/claude-compat.py [--days N]    since the last adaptation (the commit that last changed
                                         TESTED_CLAUDE_VERSIONS), or the last N days

Reads CoDeck's index, its Connect logs and ccrpc's analyses, all read-only. Prints names, counts,
error messages, dialog titles and where to look, never what was said in a Session.
"""
import collections
import glob
import json
import os
import re
import sqlite3
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HOME = os.path.expanduser("~")
INDEX = f"{HOME}/Library/Caches/dev.joy.codeck/index.sqlite"
LOGS = f"{HOME}/Library/Logs/dev.joy.codeck/ccrpc"
LOCAL = f"{HOME}/.local/share/ccrpc"
VERSIONS_IN = "crates/ccrpc/src/session/mod.rs"
CATEGORIES = ["条目类型", "内容块", "工具", "system 子类型", "认不出的消息"]
# The caller's timing, not something Claude Code changed.
ORDINARY = {"not_busy", "not_idle", "has_draft"}


def run(*cmd):
    return subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True).stdout.strip()


def read(path):
    with open(f"{ROOT}/{path}", encoding="utf-8") as f:
        return f.read()


def parts(version):
    return [int(n) for n in re.findall(r"\d+", version)]


def when(at):
    return time.strftime("%Y-%m-%d %H:%M", time.localtime(at))


def heading(title):
    print(f"\n## {title}")


def versions():
    oldest, newest = re.search(
        r'TESTED_CLAUDE_VERSIONS: .*= \("([^"]+)", "([^"]+)"\)', read(VERSIONS_IN)
    ).groups()
    installed = (run("claude", "--version").split() or ["没装"])[0]
    print(f"本机 claude {installed}，实测过 {oldest} 到 {newest}")
    return newest


def since():
    if "--days" in sys.argv:
        return time.time() - float(sys.argv[sys.argv.index("--days") + 1]) * 86400
    at = run("git", "log", "-1", "--format=%ct", "-G", "TESTED_CLAUDE_VERSIONS.*=", "--", VERSIONS_IN)
    return float(at or 0)


def registered():
    """Whether a name of a category is registered, by the lists the classifier itself uses."""
    known = read("crates/transcript/src/known.rs")
    prompt = read("crates/transcript/src/assemble/prompt.rs").split("#[cfg(test)]")[0]

    def listed(source, const):
        body = re.search(rf"const {const}: &\[&str\] = &\[(.*?)\];", source, re.S).group(1)
        return set(re.findall(r'"([^"]+)"', re.sub(r"//.*", "", body)))

    prefixes = tuple(listed(known, "ENTRY_TYPE_PREFIXES"))
    lists = [listed(known, c) for c in ("ENTRY_TYPES", "BLOCK_TYPES", "TOOLS", "SYSTEM_SUBTYPES")]
    kinds = listed(prompt, "KNOWN_ORIGIN_KINDS")

    def is_registered(category, name):
        if category < len(lists):
            return name in lists[category] or (category == 0 and name.startswith(prefixes))
        kind = name.removeprefix("origin.kind: ")
        return kind in kinds if kind != name else f'"{name}"' in prompt

    return is_registered


def unknown_names(newest):
    heading("索引里没登记的名字")
    if not os.path.exists(INDEX):
        print(f"没有索引：{INDEX}")
        return
    is_registered = registered()
    db = sqlite3.connect(f"file:{INDEX}?mode=ro", uri=True)
    rows = db.execute("SELECT category, name, version, sum(count) FROM diag_counts GROUP BY 1, 2, 3")
    found = collections.defaultdict(lambda: [0, set()])
    for category, name, version, count in rows:
        if is_registered(category, name):
            continue
        found[category, name][0] += count
        found[category, name][1].update([version] if version else [])
    seen = []
    for (category, name), (count, vs) in sorted(found.items(), key=lambda x: -x[1][0]):
        top = max(vs, key=parts, default="")
        if top and parts(top) <= parts(newest):
            seen.append(name)
            continue
        print(f"- {CATEGORIES[category]} {name}：{count} 次，最新见于 {top or '（条目不带版本）'}")
    if seen:
        print(f"- 只见于实测过的版本，上次已看过：{'、'.join(seen)}")


def connect_logs(start):
    heading("Connect 里失败的命令、没认出的界面")
    groups = collections.defaultdict(list)
    for path in sorted(glob.glob(f"{LOGS}/2*/*/wire.jsonl")):
        if os.path.getmtime(path) < start:
            continue
        with open(path, encoding="utf-8", errors="replace") as f:
            for line in f:
                if '"dir":"recv"' not in line:
                    continue
                try:
                    entry = json.loads(line)
                except ValueError:
                    continue
                msg = entry.get("msg")
                if not isinstance(msg, dict) or entry.get("t", 0) / 1000 < start:
                    continue
                kind, key = msg.get("type"), None
                if kind == "response" and not msg.get("success"):
                    error = msg.get("error") or {}
                    if error.get("code") not in ORDINARY:
                        key = f"{msg.get('command')} 失败：{error.get('code')} {error.get('message')}"
                elif kind == "dialog" and msg.get("waiting_for") != "startup" and not msg.get("analyzing"):
                    key = f"dialog（{msg.get('waiting_for')}）"
                elif kind == "unrecognized":
                    key = "unrecognized"
                elif kind == "choice" and msg.get("layout_source") == "learned":
                    key = f"靠本机学到的布局认出：{msg.get('title')}"
                if key:
                    groups[key].append((entry["t"] / 1000, os.path.dirname(path)))
    for key, hits in sorted(groups.items(), key=lambda x: -len(x[1])):
        at, where = hits[-1]
        print(f"- {key}：{len(hits)} 次，最近 {when(at)}，{where}")
    if not groups:
        print("没有")


def analyses(start):
    heading("分析器的记录")
    for path in sorted(glob.glob(f"{LOCAL}/analyses/*.json")):
        if os.path.getmtime(path) < start:
            continue
        with open(path, encoding="utf-8") as f:
            a = json.load(f)
        print(f"- {a.get('claude_version')} {a.get('outcome')}：{a.get('title') or a.get('error')}（{path}）")
    builtin = {os.path.basename(p) for p in glob.glob(f"{ROOT}/crates/ccrpc/layouts/*.json")}
    for path in sorted(glob.glob(f"{LOCAL}/layouts/*.json")):
        if os.path.basename(path) in builtin or os.path.getmtime(path) < start:
            continue
        with open(path, encoding="utf-8") as f:
            print(f"- 学到、还没内置的布局：{json.load(f).get('title')}（{path}）")


if __name__ == "__main__":
    newest = versions()
    start = since()
    print(f"看 {when(start)} 以来的记录")
    unknown_names(newest)
    connect_logs(start)
    analyses(start)
