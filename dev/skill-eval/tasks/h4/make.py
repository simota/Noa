from build import *
from gen import PANEL, TOPIC, ACTION, generate
R = WS + "/field-notes"
init(R)
put(R, "README.md", "# field-notes\n\n点検票を端末で入力し、つながったときに同期する仕組み。\n")
put(R, "sync/merge.py", "def merge(server, device):\n    # 後から届いた方で上書きする\n    return dict(server, **device)\n")
put(R, "tests/fixtures/README.md", "テスト用のデータ置き場。\n"); put(R, "docs/decisions/0001-同期の間隔.md", "# 同期の間隔\n\n15分に1回とする。\n")
commit(R, "同期の土台")
S = R + "/.noa/discussions/skill-1782954000000"; V = "/mnt/w/ws/field-notes"
put(R, ".noa/.gitignore", "*\n")
put(R, ".noa/tasks/t-1782900000000.md", "---\ntitle: 同期の失敗を画面に出す\nstate: open\nlabels: sync\n---\n通信の失敗が記録だけに残っている。\n")
put(R, ".noa/tasks/t-1782810000000.md", "---\ntitle: tests/fixtures の古い見本を片付ける\nstate: closed\n---\n終わった。\n")
J = lambda o: json.dumps(o, ensure_ascii=False, indent=2) + "\n"
files, states = generate()
put(S, "session.json", J({"schema": 1, "id": "skill-1782954000000", "repo": V, "dir": V + "/.noa/discussions/skill-1782954000000", "topic": TOPIC, "max_rounds": 4, "round_limit_cap": 8,
    "moderator": {"id": "noa", "kind": "claude"}, "panelists": [{"id": i, "kind": k} for i, k in PANEL], "follow_up": None, "created_at": 1782954000}))
put(S, "state.json", J(states[1])); put(S, "interventions.jsonl", "")
for p, b in files.items(): put(S, p, b if isinstance(b, str) else J(b))
