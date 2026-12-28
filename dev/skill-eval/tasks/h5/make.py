from build import *
R = WS + "/portal"
init(R)
def lines(n, tag): return [f"{tag} {i}" for i in range(1, n + 1)]
def save(root, rel, ls): put(root, rel, "\n".join(ls) + "\n")
def edit(root, rel, changes):
    ls = open(f"{root}/{rel}", encoding="utf-8").read().splitlines()
    for i, v in changes.items(): ls[i - 1] = v
    save(root, rel, ls)
save(R, "README.md", ["# 社内ポータル", "", "お知らせと申請をまとめる。"])
save(R, "src/app.ts", lines(60, "export const step ="))
save(R, "src/お知らせ/一覧.ts", lines(48, "// 一覧の行"))
save(R, "src/お知らせ/詳細 表示.ts", lines(40, "// 詳細の行"))
save(R, "src/申請/休暇.ts", lines(52, "// 休暇の行"))
save(R, "src/申請/経費.ts", lines(44, "// 経費の行"))
save(R, "src/lib/date.ts", lines(36, "// date line")); save(R, "src/lib/format money.ts", lines(30, "// money line"))
save(R, "docs/画面 一覧.md", lines(30, "- 画面")); save(R, "docs/運用.md", lines(24, "- 運用"))
save(R, "config/menu.json", ["{", *[f'  "item{i}": {i},' for i in range(1, 20)], '  "end": 0', "}"])
save(R, ".gitignore", ["dist/", "*.log"])
commit(R, "ポータルの土台")
W = {}
def branch(name, where):
    W[name] = f"{WS}/wt/{where}"; git(R, "worktree", "add", "-q", "-b", name, W[name], "main"); return W[name]
os.makedirs(WS + "/wt")
notice, leave = branch("feature/お知らせ-検索", "お知らせ 検索"), branch("feature/leave-request", "leave")
# main moves on after two branches were cut.
edit(R, "src/lib/date.ts", {5: "// 西暦と和暦を切り替える", 6: "export const era = true"}); edit(R, "config/menu.json", {4: '  "item3": 30,'}); commit(R, "和暦の表示")
money = branch("fix/経費-端数", "keihi")
edit(R, "docs/運用.md", {2: "- 障害の連絡先は当番表を見る"}); edit(R, "src/お知らせ/詳細 表示.ts", {12: "// 既読の印を付ける"}); commit(R, "連絡先と既読の印")
edit(R, "src/app.ts", {50: "export const step = 'audit'"}); commit(R, "監査の段を足す")
theme = branch("chore/theme", "theme")
# feature/お知らせ-検索: three commits, then staged, unstaged and untracked work.
edit(notice, "src/お知らせ/一覧.ts", {10: "// 検索語で絞り込む", 11: "export const query = ''"}); commit(notice, "一覧の絞り込み")
edit(notice, "src/お知らせ/詳細 表示.ts", {12: "// 検索語を強調する"}); save(notice, "src/お知らせ/検索 条件.ts", lines(26, "// 条件の行")); commit(notice, "検索の条件")
edit(notice, "src/app.ts", {20: "export const step = 'search'"}); commit(notice, "検索の段を足す")
git(notice, "mv", "docs/画面 一覧.md", "docs/画面の一覧.md")
edit(notice, "config/menu.json", {12: '  "item11": 110,'})
save(notice, "メモ/検索 の案.txt", ["前方一致で始める"])
save(notice, "dist/bundle.js", ["ignored"])
# feature/leave-request: a committed rename and an edit that meets main and the notice branch.
git(leave, "mv", "src/申請/休暇.ts", "src/申請/休暇 申請.ts"); edit(leave, "src/lib/date.ts", {5: "// 半休を扱う"}); commit(leave, "休暇申請の改名と半休")
edit(leave, "src/app.ts", {20: "export const step = 'leave'"}); commit(leave, "休暇の段を足す")
edit(leave, "src/申請/休暇 申請.ts", {8: "// 午前と午後"}); git(leave, "add", "-A"); edit(leave, "src/申請/休暇 申請.ts", {30: "// 残日数"})
# fix/経費-端数: one commit, a staged deletion, an unstaged edit shared with main's own checkout.
edit(money, "src/申請/経費.ts", {14: "// 1円未満は切り捨てる"}); edit(money, "src/lib/format money.ts", {3: "export const floor = Math.floor"}); commit(money, "端数を切り捨てる")
git(money, "rm", "-q", "docs/画面 一覧.md"); edit(money, "docs/運用.md", {20: "- 経費の締めは毎月5日"})
save(money, "tests/経費.test.ts", lines(12, "// test"))
# chore/theme: nothing committed, two files in progress.
edit(theme, "config/menu.json", {18: '  "item17": 170,'}); save(theme, "src/theme/dark mode.css", lines(9, "/* dark */"))
# The main checkout itself.
edit(R, "docs/運用.md", {22: "- 夜間の停止は第2火曜"}); edit(R, "README.md", {3: "お知らせ・申請・経費をまとめる。"}); git(R, "add", "README.md")
remap(R)
