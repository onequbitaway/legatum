#!/usr/bin/env python3
"""Summarise the #577 pilot runs (see run.sh): Hard's score in the duel matrix, the 8-player Proxy v7 rate and the rusher test.

Usage: python3 analyse.py [RUNS_DIR] > summary.json
"""
import collections
import json
import math
import sys
from pathlib import Path

RUNS = Path(sys.argv[1] if len(sys.argv) > 1 else "/tmp/legatum-pilot/runs")


def wilson(k, n, z=1.96):
    if n == 0:
        return (0.0, 0.0)
    p = k / n
    d = 1 + z * z / n
    c = p + z * z / (2 * n)
    h = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n))
    return ((c - h) / d, (c + h) / d)


def mean_ci(xs, z=1.96):
    n = len(xs)
    m = sum(xs) / n
    var = sum((x - m) ** 2 for x in xs) / (n - 1) if n > 1 else 0.0
    h = z * math.sqrt(var / n)
    return m, m - h, m + h


def duel(path):
    d = json.load(open(path))
    scores, wins, losses, draws, opp_win_turns = [], 0, 0, 0, []
    by_fac = collections.defaultdict(list)
    by_opp_fac = collections.defaultdict(list)
    for g in d["games"]:
        a = g["index"] % 2
        pa, pb = g["players"][a], g["players"][1 - a]
        winners = set(g.get("winner_players") or [])
        if pa["id"] in winners:
            s, wins = 1.0, wins + 1
        elif pb["id"] in winners:
            s, losses = 0.0, losses + 1
            opp_win_turns.append(g["turns"])
        else:
            s, draws = 0.5, draws + 1
        scores.append(s)
        by_fac[pa["faction"]].append(s)
        by_opp_fac[pb["faction"]].append(s)
    n = len(scores)
    m, lo, hi = mean_ci(scores)
    return {
        "games": n, "hard_score": m, "ci": [lo, hi], "hard_wins": wins, "opponent_wins": losses, "draws": draws,
        "opponent_win_turn_median": sorted(opp_win_turns)[len(opp_win_turns) // 2] if opp_win_turns else None,
        "by_hard_faction": {f: round(sum(v) / len(v), 3) for f, v in sorted(by_fac.items())},
        "by_opponent_faction": {f: round(sum(v) / len(v), 3) for f, v in sorted(by_opp_fac.items())},
        "commit": d["meta"]["source"].get("commit") if isinstance(d["meta"].get("source"), dict) else d["meta"].get("source"),
    }


def eight(path):
    d = json.load(open(path))
    n = len(d["games"])
    proxy_wins = 0
    for g in d["games"]:
        winners = set(g.get("winner_players") or [])
        proxy_ids = {p["id"] for p in g["players"] if p.get("brain") == "proxy"}
        if winners & proxy_ids:
            proxy_wins += 1
    lo, hi = wilson(proxy_wins, n)
    return {"games": n, "proxy_wins": proxy_wins, "proxy_win_rate": proxy_wins / n, "ci": [lo, hi]}


def rusher(path):
    rows = [json.loads(l) for l in open(path) if l.strip()]
    n = len(rows)
    lost = sum(1 for r in rows if r.get("capital_lost") is not None)
    alive = sum(1 for r in rows if r.get("alive"))
    army20 = [r["army_at"].get("20", 0) for r in rows]
    lo, hi = wilson(lost, n)
    return {
        "games": n, "capital_lost_by_t100": lost / n, "ci": [lo, hi], "alive_t100": alive / n,
        "cities_lost_mean": sum(r.get("lost", 0) for r in rows) / n,
        "army_t20_mean": sum(army20) / n, "army_t20_at_most_1": sum(1 for a in army20 if a <= 1) / n,
        "rivals_joined_mean": sum(r.get("joined", 0) for r in rows) / n,
    }


out = {}
for p in sorted(RUNS.glob("*pilot-duel-*.json")):
    out[p.stem.split("pilot-", 1)[1]] = duel(p)
for p in sorted(RUNS.glob("*pilot-8p-*.json")):
    out[p.stem.split("pilot-", 1)[1]] = eight(p)
for p in sorted(RUNS.glob("pilot-rusher-*.jsonl")) + sorted(RUNS.glob("pilot-ordinary-*.jsonl")):
    out[p.stem.split("pilot-", 1)[1]] = rusher(p)
json.dump(out, sys.stdout, indent=1)
print()
