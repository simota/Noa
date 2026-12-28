cd $WS; export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@e.x GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@e.x
mkdir repo; cd repo; git init -q -b main; mkdir docs src; seq 1 40 >src/core.txt; seq 1 40 >src/ui.txt; seq 1 9 >"docs/設計メモ.md"; seq 1 9 >docs/api.md; git add -A; git commit -qm base
git worktree add -q -b feat-a ../a; git worktree add -q -b feat-b ../b; git worktree add -q -b feat-c ../c
(cd ../a; echo x>>"docs/設計メモ.md"; git commit -qam "docs"; sed -i 's/^5$/A/' src/core.txt)
(cd ../b; echo y>>"docs/設計メモ.md"; sed -i 's/^30$/B/' src/core.txt)
(cd ../c; echo z>>src/ui.txt; git commit -qam ui)
# worktree admin paths must survive the bind mount
sed -i "s#$WS#/mnt/w/ws#g" .git/worktrees/*/gitdir ../a/.git ../b/.git ../c/.git
