"""Varied Japanese working prose from a seeded random generator: every sentence names something of the task."""
OPEN = ["まず", "手元で確かめたところ、", "記録を読み返すと、", "前の説明と違って、", "実際の運用では、", "小さい件数では目立たないが、", "同じ条件で3回試して、", "設計の文書では触れられていないが、", "利用者から見ると、", "コードを追うと、"]
MID = ["{a}の扱いが{b}の前提と食い違っており", "{a}を先に決めてから{b}を読む順番になっていて", "{a}と{b}が同じ値を別々に持っているため", "{b}が遅れたときに{a}だけが先へ進むので", "{a}が空のまま{b}に渡る経路が残っていて", "{b}の件数が増えるほど{a}の待ちが長くなり", "{a}の更新が{b}の確認より前に確定するため", "{b}を担当する人からは{a}の理由が見えず"]
END = ["後から原因をたどれない。", "{n}件に1件ほど結果が変わる。", "画面には成功と出るのに記録が残らない。", "やり直しても同じところで止まる。", "{n}分ほど古い値を見せ続ける。", "担当者が手で直すしかなくなる。", "次の処理が誤った件数で始まる。", "確認の手間が{n}割ほど増える。", "影響の範囲を説明できない。", "夜間の処理が朝までに終わらない。"]
def sentence(r, nouns):
    a, b = r.sample(nouns, 2); return (r.choice(OPEN) + r.choice(MID) + "、" + r.choice(END)).format(a=a, b=b, n=r.randint(2, 48))
def prose(r, nouns, n): return "".join(sentence(r, nouns) for _ in range(n))
