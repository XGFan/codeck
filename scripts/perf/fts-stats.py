"""Aggregate statistics of a CoDeck full-text index (msg_text), to compare synthetic data with real.

python3 -I scripts/perf/fts-stats.py <cache dir>/index.sqlite [term ...]

Opens the index read-only and prints counts and sizes only, never text.
"""
import json
import sqlite3
import statistics
import sys

ROLES = {0: "user", 1: "assistant", 2: "toolInput"}


def is_han(c):
    o = ord(c)
    return (0x3400 <= o <= 0x4DBF or 0x4E00 <= o <= 0x9FFF or 0xF900 <= o <= 0xFAFF
            or 0x20000 <= o <= 0x2FA1F or 0x30000 <= o <= 0x323AF)


def main(db, terms):
    conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    per = {}
    pairs = set()
    for role, body in conn.execute("SELECT role, body FROM msg_text"):
        s = per.setdefault(ROLES.get(role, str(role)), {"docs": 0, "bytes": 0, "hanDocs": 0, "han": []})
        s["docs"] += 1
        s["bytes"] += len(body.encode())
        han = 0
        prev = None
        for c in body:
            if is_han(c):
                han += 1
                if prev is not None:
                    pairs.add(prev + c)
                prev = c
            else:
                prev = None
        if han:
            s["hanDocs"] += 1
            s["han"].append(han)
    out = {}
    for role, s in per.items():
        han = s.pop("han")
        s["hanDocShare"] = round(s["hanDocs"] / s["docs"], 3) if s["docs"] else 0
        s["hanPerHanDoc"] = {"median": statistics.median(han), "mean": round(statistics.fmean(han), 1)} if han else None
        out[role] = s
    total = {k: sum(s[k] for s in out.values()) for k in ("docs", "bytes", "hanDocs")}
    files = conn.execute("SELECT count(*), sum(parsed_offset) FROM files WHERE source = 'claude'").fetchone()
    result = {
        "roles": out,
        "total": total,
        "distinctHanPairs": len(pairs),
        "sourceFiles": files[0],
        "sourceBytes": files[1],
        "textBytesPerSourceByte": round(total["bytes"] / files[1], 4) if files[1] else None,
        "terms": {t: conn.execute("SELECT count(*) FROM msg_text WHERE instr(body, ?) > 0", (t,)).fetchone()[0] for t in terms},
    }
    print(json.dumps(result, ensure_ascii=False, indent=1))


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2:])
