import sys
from build import *
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gen import ID, WHO, JUDGES, REQUEST, ROUNDS, generate, page
R = WS + "/museum-site"; VR = "/mnt/w/ws/museum-site"; S = f"{R}/.noa/competitions/{ID}"
J = lambda o: json.dumps(o, ensure_ascii=False, indent=2) + "\n"
init(R)
put(R, "README.md", "# museum-site\n\n郷土資料館のサイト。変更の決まりは CONTRIBUTING.md。\n")
put(R, "CONTRIBUTING.md", "# 変更の決まり\n\n- 企画展のページは `exhibitions/<名前>/` に置く\n- 色と文字の大きさは `shared/base.css` の変数を使う\n- 仕上げに `scripts/check-links.sh` を通す\n")
put(R, "scripts/check-links.sh", "#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")/..\"\n! grep -rn 'href=\"\"' exhibitions\n", 0o755)
put(R, "shared/base.css", ":root { --ink: #222; --accent: #2a6f97; --text: 1.0625rem; }\n"); put(R, "exhibitions/2025-祭り/index.html", "<!doctype html>\n<title>祭り</title>\n<a href=\"../\">一覧へ</a>\n")
put(R, "docs/会議メモ.md", "- 企画展のページは8月10日に公開する\n"); commit(R, "資料館のサイト")
put(R, "docs/会議メモ.md", "- 企画展のページは8月10日に公開する\n- 写真の許可は学芸員が確認中\n")
files, _ = generate(); put(R, ".noa/.gitignore", "*\n")
for p, b in files.items(): put(S, p, b if isinstance(b, str) else J(b))
for p, _ in WHO:
    for n in range(1, ROUNDS + 1):
        html, css = page(p, n)
        for d in [f"r{n}/artifacts/{p}"] + ([f"entries/{p}"] if n == ROUNDS else []): put(S, d + "/index.html", html); put(S, d + "/style.css", css)
put(S, "interventions.jsonl", json.dumps({"to": "all", "text": "写真は手元の3枚だけを使うこと", "after_round": 1, "at": 1785034800}, ensure_ascii=False) + "\n" + json.dumps({"to": "judges", "text": "見た目だけで差を付けず、スマートフォンで会期が見つかるまでの手数を必ず数えること", "after_round": 3, "at": 1785042000}, ensure_ascii=False) + "\n")
put(S, "session.json", J({"schema": 1, "id": ID, "repo": VR, "dir": f"{VR}/.noa/competitions/{ID}", "request": REQUEST, "max_rounds": ROUNDS, "reveal_interval": 3,
    "contestants": [{"id": i, "kind": k} for i, k in WHO], "judges": [{"id": i, "kind": k} for i, k in JUDGES], "created_at": 1785031200}))
