#!/bin/bash
# sel.sh SETFILE COND REP ID
S=$(cd "$(dirname "$0")" && pwd); export MODEL=${MODEL:?the model to test}; f=$1 c=$2 r=$3 i=$4
d=$S/runs/sel-$(basename $f .jsonl)-$MODEL/$c-$r-$i; [ -s $d/done ] && exit 0; mkdir -p $d/box/{home/.claude/skills,ws,bin}
cp -rL $S/cond/$c/. $d/box/home/.claude/skills/; printf '#!/bin/sh\necho "{\\"paneId\\":1}"\n' > $d/box/bin/Noa; chmod +x $d/box/bin/Noa
(cd $d/box/ws; git init -q -b main; mkdir -p src docs; echo '# app' >README.md; echo 'fn load(){}' >src/config.rs; echo '# spec' >docs/spec.md; git add -A; git -c user.name=t -c user.email=t@e commit -qm init)
jq -r --arg i $i 'select(.id==$i)|.prompt' $f > $d/prompt.txt
unshare -m -p -f --mount-proc $S/sel_inner.sh $d >$d/out.jsonl 2>$d/err; 
got=$(jq -r 'select(.type=="assistant")|.message.content[]?|select(.type=="tool_use" and .name=="Skill")|.input.skill' $d/out.jsonl | head -1)
jq -c --arg i $i --arg c $c --arg r $r --arg g "${got:-none}" 'select(.id==$i)|{id,cond:$c,rep:$r,expect,got:$g,ok:(($g==.expect) or ((.accept//[])|index($g)!=null))}' $f >$d/done; rm -rf $d/box
