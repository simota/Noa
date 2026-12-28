import sys
from build import *
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gen import ID, PANEL, TOPIC, NOTES, generate
R = WS + "/helpdesk-plan"; S = f"{R}/.noa/discussions/{ID}"; VR = "/mnt/w/ws/helpdesk-plan"
J = lambda o: json.dumps(o, ensure_ascii=False, indent=2) + "\n"
init(R)
put(R, "README.md", "# helpdesk-plan\n\n問い合わせ窓口の見直しの資料置き場。\n")
put(R, "docs/問い合わせ集計.md", "# 問い合わせの集計(4〜6月)\n\n| 部門 | 月平均 | 他部門へ回した件数 |\n|---|---|---|\n| 総務 | 640 | 210 |\n| 情報システム | 720 | 190 |\n| 経理 | 330 | 95 |\n| 施設 | 210 | 75 |\n")
commit(R, "集計を置く"); put(R, "docs/部門の声.md", "- 経理: 締め日の前後は電話に出られない\n- 施設: 故障は写真があると早い\n"); commit(R, "部門の声")
put(R, "docs/部門の声.md", open(R + "/docs/部門の声.md").read() + "- 総務: 当番の負担が偏っている(聞き取り中)\n")
files, state = generate(); put(R, ".noa/.gitignore", "*\n")
for p, b in files.items(): put(S, p, b if isinstance(b, str) else J(b))
put(S, "state.json", J(state)); put(S, "interventions.jsonl", "".join(json.dumps(n, ensure_ascii=False) + "\n" for n in NOTES))
put(S, "session.json", J({"schema": 1, "id": ID, "repo": VR, "dir": f"{VR}/.noa/discussions/{ID}", "topic": TOPIC, "max_rounds": 10, "round_limit_cap": 20, "moderator": {"id": "noa", "kind": "codex"},
    "panelists": [{"id": i, "kind": k} for i, k in PANEL], "follow_up": None, "created_at": 1784512800}))
