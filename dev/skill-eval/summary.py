#!/usr/bin/env python3
"""summary.py ROUND: scores, medians and costs per task and condition."""
import json, statistics as st, sys, pathlib, collections
r = pathlib.Path(__file__).parent / "runs" / sys.argv[1]
runs = collections.defaultdict(list)
seen = {}
for l in open(r / "key.jsonl"):
    k = json.loads(l); seen[k["id"]] = k
for i, k in seen.items():
    d = r / k["task"] / i
    try: g = json.loads((d / "grade.json").read_text())
    except Exception: g = {"score": None, "critical": ["NO GRADE"]}
    try: x = json.loads((d / "result.json").read_text())
    except Exception: x = {}
    skills = []
    for l in open(d / "out.jsonl"):
        try: m = json.loads(l)
        except ValueError: continue
        if m.get("type") == "assistant":
            skills += [c["input"].get("skill") for c in m["message"]["content"] if c.get("type") == "tool_use" and c["name"] == "Skill"]
    runs[k["task"], k["cond"]].append(dict(rep=k["rep"], id=i, score=g["score"], crit=g.get("critical"), cost=x.get("total_cost_usd") or 0, turns=x.get("num_turns"), wall=k["wall"], out=(x.get("usage") or {}).get("output_tokens"), sub=x.get("subtype"), rc=k["rc"], skills=skills))
conds = sorted({c for _, c in runs}); tasks = sorted({t for t, _ in runs})
med = {}
for t in tasks:
    for c in conds:
        v = sorted(runs[t, c], key=lambda z: z["rep"])
        if not v: continue
        med[t, c] = {f: st.median([z[f] or 0 for z in v]) for f in ("score", "cost", "turns", "wall", "out")}
        print(t, c, "scores", [z["score"] for z in v], "med", med[t, c]["score"], "cost %.2f" % med[t, c]["cost"], "turns", med[t, c]["turns"], "wall", med[t, c]["wall"], "crit", [z["crit"] for z in v if z["crit"]], "skills", [",".join(z["skills"]) or "-" for z in v], [z["sub"] for z in v if z["sub"] != "success"] or "")
for c in conds:
    ts = [t for t in tasks if (t, c) in med]
    print(c, "mean of medians %.1f" % st.mean(med[t, c]["score"] for t in ts), "total median cost %.2f" % sum(med[t, c]["cost"] for t in ts))
base = sys.argv[2] if len(sys.argv) > 2 else "A"
for c in conds:
    if c != base:
        q = {t: med[t, c]["cost"] / med[t, base]["cost"] for t in tasks if (t, c) in med and (t, base) in med and med[t, base]["cost"]}
        print(f"cost {c}/{base}", {t: round(v, 2) for t, v in q.items()}, "mean %.2f" % st.mean(q.values()))
