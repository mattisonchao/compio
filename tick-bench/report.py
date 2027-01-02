#!/usr/bin/env python3
"""report.py <out file>: a table for each scenario, median (min to max) of the rounds. `*` = the rounds don't overlap with those of either default."""
import collections, statistics, sys
VERSIONS = ["default", "default-again", "interval-250us", "interval-1ms", "rule", "yield_now"]
data = collections.defaultdict(list); metrics = collections.defaultdict(list); scenarios = []
for line in open(sys.argv[1]):
    _, s, v, m, x = line.split(); data[s, m, v].append(float(x))
    if s not in scenarios: scenarios.append(s)
    if m not in metrics[s]: metrics[s].append(m)
def number(x): return f"{x:,.0f}" if x >= 1000 else f"{x:.3g}"
for s in scenarios:
    print(f"\n### {s}\n\n| | " + " | ".join(VERSIONS) + " |\n|---|" + "---|" * len(VERSIONS))
    for m in metrics[s]:
        ref = data[s, m, "default"] + data[s, m, "default-again"]; row = []
        for v in VERSIONS:
            x = data[s, m, v]
            if not x: row.append("-"); continue
            apart = not v.startswith("default") and ref and (min(x) > max(ref) or max(x) < min(ref))
            row.append(f"{number(statistics.median(x))} ({number(min(x))} to {number(max(x))}){' *' if apart else ''}")
        print(f"| {m} | " + " | ".join(row) + " |")
