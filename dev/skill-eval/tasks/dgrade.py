import json, sys, pathlib
want = set(sys.argv[2:]); p = pathlib.Path(sys.argv[1]) / "ws/answer.txt"
got = {l.strip() for l in p.read_text().splitlines() if l.strip()} if p.exists() else set()
print(json.dumps({"score": round(100 * len(want & got) / len(want | got)), "critical": []}, ensure_ascii=False))
