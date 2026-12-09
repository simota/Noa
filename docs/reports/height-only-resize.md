# 同幅の高さ拡大を、全履歴の再構築から末尾行の移動へ

## 目標と判定

基準は `99fe59ceff82b660033278c53b0cacee70f35bf3`（v0.9.33）。
作業開始時の差分はなく、955コミットの履歴を取得した。
主目標は **保持履歴100,000行・120列・40→41行・カーソル最下行での
`Terminal::resize` 完了時間を100倍以上改善すること**。
文字・属性・折り返し・座標・保持上限・スナップショットの契約も維持する。
実装前の定義は [contract.md](height-only-resize/contract.md) に保存した。

**固定主ケースの性能条件は達成した。** 最初の各31標本で中央値792.02倍、
最短変更前÷最長変更後159.32倍。補助ケースの外れ値を受け、追加測定前に
[確認実験の条件](height-only-resize/replication.md) を固定した。
外れ値を捨てず各62標本を合わせても、中央値845.23倍、最短変更前÷最長変更後
**150.62倍**となった。分類は「実測で支持」であり、全環境の応答時間保証ではない。

コードベース半減とリポジトリの過去全バグのPBT化は、今回選択した目標ではない。
抽象的な依頼を、現在のコードで確認した対話操作のボトルネックへ具体化した。
全履歴のバグ網羅や実装全体の形式証明としては報告しない。

## 同じ条件での比較

Linux x86_64、Intel Xeon Platinum 8573C、Rust/Cargo 1.92.0、既存release profile。
各標本は新しい端末に同じ番号付き・8色のASCIIログを投入し、64 MiBの履歴上限、
行数上限なしで保持する。圧縮を無効にし、deferred packingを確定してから測定。
各ケース3回のウォームアップ後31回、確認実験でも同じ31回を測った。
他のビルド・テストは停止し、完了した同期resizeだけを `Instant` で計測した。
準備・結果の全文ダイジェスト・破棄は測定区間外である。

以下は各62標本を合わせた結果。単位はms。

| 履歴行数 | 増加行数 | 旧snapshot保持 | 変更前中央値 | 変更後中央値 | 中央値比 | 最短前÷最長後 |
| ---: | ---: | :---: | ---: | ---: | ---: | ---: |
| **100,000** | **1** | **なし** | **126.884547** | **0.150118** | **845.23** | **150.62** |
| 0 | 1 | なし | 0.000294 | 0.000315 | 0.93 | 0.09 |
| 1 | 1 | なし | 0.017626 | 0.000852 | 20.69 | 12.16 |
| 1,000 | 1 | なし | 1.019185 | 0.098636 | 10.33 | 0.53 |
| 100,000 | 40 | なし | 124.705049 | 0.161586 | 771.76 | 88.77 |
| 100,000 | 1 | あり | 109.301177 | 0.150939 | 724.14 | 1.12 |

100倍の必須条件は事前に固定した太字の主ケース。補助ケースをその達成件数に
数えていない。主ケースの全標本範囲は、変更前97.348–319.852 ms、変更後
0.143–0.646 ms。6ケースすべてで全テキストのダイジェストが前後一致した。
属性や座標の正しさは、別のセル単位モデル検査で確認している。

無履歴ケースの中央値は21.5 ns増えた。この経路は変更していないが、測定上の
小差を「必ず無退行」とは言い換えない。snapshot共有ケースの変更後最大値
85.404 msも保持している。追加測定では同ケース最大0.690 msだったが、最初の
外れ値にはCPU時間を記録していないため原因は確定していない。
40行拡大の確認実験最大1.193 msには約1.202 msのスレッドCPU時間があり、
すべての遅延をOSのスケジューリングだけで説明する根拠もない。

補助CPU時計は追加実験の壁時計区間の外に置き、前後に同一のハーネスを使った。
CPU値で壁時計標本を除外・補正したり、性能指標を切り替えたりしていない。
初回変更後の計測器は [保存ソース](height-only-resize/benchmark-first-run.rs) が
記録済みSHA-256 `1c116213…` と一致する。
初回変更前の整形前ソース `99ea2016…` はhashを記録したが、そのバイト列を保存し損ねた。
整形後ソース・元の測定出力は残しているものの、この初回ソースをバイト単位で
再取得する手順は未提供である。確認実験は前後とも保存済みの同一ソース `ff2cfd94…` を
使用し、単独でも100倍条件を満たす。統合判定では初回の全標本も引き続き含めている。

初回の6ケース全体（入力生成・ダイジェストを含む）の子プロセス最大RSSは
61,224→32,140 KiB、CPU時間は26.393→13.978秒、壁時計は26.534→14.007秒。
これはベンチマーク全体の資源観測であり、resize単体の割当量ではない。
外部サービスや追加workerによる高速化ではなく、既存の同じ資源条件で仕事を減らした。

生データと機械判定:

- [初回変更前](height-only-resize/baseline-benchmark.jsonl)、[初回変更後](height-only-resize/final-benchmark.jsonl)
- [確認変更前](height-only-resize/baseline-repeat-benchmark.jsonl)、[確認変更後](height-only-resize/final-repeat-benchmark.jsonl)
- [初回判定](height-only-resize/comparison.json)、[全62標本の判定](height-only-resize/confirmation.json)
- [環境・基準](height-only-resize/baseline.json)、[変更前資源](height-only-resize/baseline-resources.json)、[変更後資源](height-only-resize/final-resources.json)

## 実装と設計判断

従来は同幅で1行増やす場合も `resize_with_reflow(..., false)` に入り、
全履歴のセルを展開して新しいスクロールバックへ再格納していた。
列数を変えない操作に、全履歴分の走査と割当が必要になっていた。

`PagedScrollback::take_tail` を追加し、必要な末尾行だけを読み順で返す。
画面側はその後ろへ旧live行を移し、足りない行だけ既定の空白で補う。

- pendingのCell行は所有権を移す。Span行は取り出す分だけ展開する。
- sealingへ到達した場合だけworker結果を待つ。結果を格納して前方を退去させる
  代わりに、元の有限batchをpendingへ戻して必要分を取り出す。
- 確定履歴は削除する末尾ページと部分的に残る境界ページだけを扱う。
  境界ページの残存行は再格納して不要なstyle/graphemeを解放する。
- 古いprefixページは同じ `Arc<PageSlot>` を保ち、圧縮状態も変えない。
  共有snapshotのページを直接書き換えない。
- `flush_all` や `evict_to_limit` を呼ばず、行を画面へ戻すために別の先頭行まで
  失うことを防ぐ。保持サイズと索引は実際に残った構成要素へ合わせる。

処理量は「取り戻すセル＋境界ページ＋必要な場合の既存sealing batch」に依存する。
履歴全体を走査しないことは、境界ページの行読取り回数とprefixのArc同一性を
検査した。無割当とは主張しない。共有sealing batchは有限範囲の複製を必要とし、
worker待機・圧縮ページ展開は主ベンチマークの時間保証に含めていない。

公開API、設定、保存形式、依存宣言、Cargo.lock、vendor、検証ゲートは変更していない。
本番の変更箇所はscrollback内部と同幅高さ拡大分岐である。

## 参照モデル、不変条件、反例

高さ増加量を `d`、履歴長を `h`、旧live行列を `L` とする。
カーソルが最下行なら `k = min(d, h)`、それ以外なら `k = 0`。
独立したモデルは、旧履歴 `H` に対し次を期待する。

```text
新履歴 = H[..h-k]
新live = H[h-k..] + L + (d-k) 個の既定空白行
新cursor.y = 旧cursor.y + k
新saved.y  = 旧saved.y + k
```

存続するセルの連結順序は変わらず、カーソルの保存領域座標も
`(h-k) + (y+k) = h+y` で変わらない。この説明は設計上の推論であり、
検査器が受理した無限領域の形式証明ではない。

| 不変条件 | 証拠・判定範囲 |
| --- | --- |
| 履歴/live境界と行順序 | 独立Vecモデル、生成操作列、有界パターン列挙 |
| セル全フィールドとsoft-wrap | 同モデル、storage単体。旧版のwide-pad反例を検出・修正 |
| live/saved cursorとpending wrap | 同モデル、変異検査。幅変更の新規仕様は追加しない |
| 選択・既存検索・copy-mode・画像の座標 | モデル＋固定統合テスト。先行操作の全意味までは検証しない |
| 保存済み検索・選択snapshotの不変性 | 後続操作との組合せ、shared packed/sealing単体検査 |
| 行数・byte推定・deferred推定・ページ索引 | storage構成要素の和と照合。前方退去後・全件取出し後も確認 |
| 無関係なprefixを読まず共有を保つ | materialize回数、Arc同一性、圧縮prefixの保持 |
| bottom以外の拡大・既定空白・領域リセット | モデルと既存回帰、同種誤りの変異検査 |

**形式証明済みは0件。実装で再現した反例は1系統。**
3,456件は、幅1–4、高さ1–4、正確な履歴長0–8、増加量1–4、3種類の行内容、
2種類のカーソル位置の有限パターン族を列挙した結果である。
この族にsoft-wrapは含まれず、別の固定回帰と生成操作列で検査する。
範囲外の全状態について証明したとは扱わない。

### 今回得た実反例

4列・2行で `abc界Z\r\n2` を入力し、高さを3行に増やす。
旧実装は最初の行の末尾にある `WIDE_PAD` 属性を消す。
新実装は行そのものを保持し、この反例に成功する。
乱択seed 1でも検出し、同じ `row_cells` 違反を保ったまま3操作へ縮小した。
原本・縮小入力・compilerとsource hashは
[counterexamples](height-only-resize/counterexamples/oracle-audit.md) に保存した。

## 過去バグとプロパティの対応

取得履歴は955コミットだが、全差分・全Issueを調べたという意味ではない。
ここでは既知修正5項目を参照し、そこから抽出した**同幅の高さ拡大に関する5性質**を
生成モデルで検査した。各性質を破る同種の誤りも再導入して検出した。
B12・B15・#118の元の修正には列幅変更時の問題が含まれるが、この生成器はその領域を
独立に検証しない。元のバグ全体のPBT化や、過去の修正前バイナリ5本の再実行としては
数えない。列幅変更を含む元の回帰テストは維持している。
新しいwide-pad問題だけは、今回の基準productionそのもので失敗を確認した。

| 根拠 | 一般化した性質 | 検出力の証拠 |
| --- | --- | --- |
| [#325 B12](https://github.com/simota/Noa/commit/414573b81059ea75128704239e3af07bda496e37) | 同幅拡大でpending-wrapを消さない | `lost_pending_wrap` → `cursor` |
| 同 B13 | 最下行の拡大で必要な履歴末尾を戻す | `no_history_pull` → `history_boundary` |
| 同 B15 | 新しい空白へ現在のペン背景を漏らさない | `pen_colored_padding` → `row_cells` |
| 同 B30 | 同幅拡大でsoft-wrapを消さない | `lost_soft_wrap` → `soft_wrap` |
| [#118](https://github.com/simota/Noa/commit/5b3d04d472160090582f00d7883b4c32692799a3) | bottom以外では旧画面上端を保つ | `pull_above_bottom` → `history_boundary` |

追加で行順逆転と保存カーソルの移動漏れも検出した。
合計7変異を隔離worktreeで実行し、すべて期待したpropertyで失敗、未変異controlは成功。
コンパイル失敗を検出成功には数えていない。
[結果・source hash](height-only-resize/mutations/results.json) と各ログ・縮小入力を保存した。
対象外の歴史バグは「PBT化済み」に数えず、元の回帰テストはすべて維持した。

## 検証結果

- 基準noa-grid: 984成功、0失敗、元からのignore 9件。
- 最終の生成テスト: **20,000シード×400操作＝8,000,000操作**、5テスト成功、
  0失敗、0ignore。高さ拡大317,353回、履歴を戻す状態58,250回、
  wide-padを含む状態15,705回、snapshot保持295,250回。
  カウンタは重複し、worker回収のタイミングで一部の到達数は変わる。
  シードと生成操作列は固定である。
- 小領域の有限検査: 3,456ケース成功。
- 7種類の同種誤りを検出。保存した基準反例の最終版replayも成功。
- 全workspace: 47 suites、4,458成功、0失敗、既存ignore 25件。
- workspaceのformat、境界検査、diff guard、登録検査、clippy `-D warnings`、
  ビルドに成功。
- `scripts/verify.sh --full --part core` の初回はdashboardビルド中に
  作業環境のディスク残量が小さくなったため安全に中断した。
  ソース・ログ・実行ファイルを保持し、自作incremental cacheだけを整理した。
  中断は成功に数えず、[中断ログ](height-only-resize/gate-core-interrupted-disk/stdout.log) を保持した。
- 最終coreゲートは14チェックすべて成功、終了コード0。
  Pythonの補助検証も61件成功した。
  [出力](height-only-resize/gate-core/stdout.log) と
  [実行条件・1,252ファイルのhash](height-only-resize/gate-core/execution.json) を保存した。
- 12個のwidgetはすべてbuildに成功。Linuxで実行したwidgetテストは、
  途中からの再実行で重複した分を除いて1,293成功、11失敗、既存ignore 3件。
  全widgetsゲートの成功としては扱わない。
- widget失敗の内訳は、一時ディレクトリの祖先をrepositoryとして検出するscaffoldの
  1件と、AF_UNIXソケットを作成できず `EPERM` になるworkflow/emberの10件。
  関係するwidgetとローカル依存156ファイルが基準版と同じであることを照合した。
  同じ未変更テスト実行ファイルを基準worktreeのcwdで動かして11件の失敗を再現し、
  独立したsocket probeも `EPERM` を返した。基準版を新規コンパイルした別実験ではない。
  [比較証拠](height-only-resize/widget-baseline-failures/results.json) を保存した。
- widgets初回は容量不足前に中断（exit 130）、未完だった3件を続けて実行
  （emberの上記失敗によりexit 1）。
  [中断までのログ](height-only-resize/gate-widgets-interrupted-disk/stdout.log) と
  [残りのログ](height-only-resize/gate-widgets-remaining/stdout.log) を保持した。
  失敗したcrateでは後続テストが実行されていないものがある。

集計・各コマンドの終了コード・環境制約は
[gate-summary.json](height-only-resize/gate-summary.json) にまとめた。
Linux側の開発依存も [版と取得記録](height-only-resize/linux-development-packages.json) を残している。
閲覧用のテストログは行末空白と末尾空行だけ整形した。元のバイト列は
[原出力アーカイブ](height-only-resize/test-output-originals.tar.gz) と
[SHA-256索引](height-only-resize/test-output-archive.json) に保持している。
性能のJSONLは整形していない。

新しい11テストを追加し、既存テストを削除・無視指定したり、lintを抑制したりしていない。
本番・オラクル・計測器の最終ハッシュは
[final-source-sha256.json](height-only-resize/final-source-sha256.json) に保存した。
実行時は基準commit上に最終差分を置いていたため、ログのHEADだけでは変更版を識別できない。
各証拠のsource hashを最終ファイルへ照合し、同じ実装・モデルであることを確認した。
生成器は状態準備に実装の印字・縮小・保持上限変更を使うため、その全操作の正しさを
独立に証明するものではない。検索についても「拡大直前の状態と座標を保つ」が対象である。

## 再実行

Rust 1.92.0、既存Cargo.lock、Python 3を使う。まず変更版のcheckoutで実行する。
以下のgrid検証にはウィンドウやGPUは不要。

```bash
python3 - <<'PY'
import hashlib, json
from pathlib import Path
manifest = Path('docs/reports/height-only-resize/final-source-sha256.json')
for path, expected in json.loads(manifest.read_text()).items():
    assert hashlib.sha256(Path(path).read_bytes()).hexdigest() == expected, path
print('recorded source hashes match')
PY
```

```bash
cargo +1.92.0 test --locked -p noa-grid

NOA_HEIGHT_SEEDS=20000 NOA_HEIGHT_STEPS=400 \
  cargo +1.92.0 test --release --locked -p noa-grid \
  --test resize_height_properties -- --nocapture --test-threads=1

NOA_HEIGHT_REPLAY=docs/reports/height-only-resize/counterexamples/baseline-seed-1-minimal.txt \
  cargo +1.92.0 test --locked -p noa-grid --test resize_height_properties \
  generated_height_growth -- --nocapture

RUSTUP_TOOLCHAIN=1.92.0 python3 bench/mutate_height_resize.py
```

性能の基準版を別worktreeに作り、同じ計測ソースを使う。ビルド完了後は、他の
ビルド・テストを止めて順に測る。入力・標本数・上限を変更しない。

```bash
git worktree add --detach ../Noa-height-baseline 99fe59ceff82b660033278c53b0cacee70f35bf3
cp crates/noa-grid/examples/bench_height_resize.rs ../Noa-height-baseline/crates/noa-grid/examples/

CARGO_TARGET_DIR="$PWD/target/height-baseline" cargo +1.92.0 build \
  --manifest-path ../Noa-height-baseline/Cargo.toml --release --locked \
  -p noa-grid --example bench_height_resize
cargo +1.92.0 build --release --locked -p noa-grid --example bench_height_resize

target/height-baseline/release/examples/bench_height_resize 31 > before.jsonl
target/release/examples/bench_height_resize 31 > after.jsonl
target/height-baseline/release/examples/bench_height_resize 31 > before-repeat.jsonl
target/release/examples/bench_height_resize 31 > after-repeat.jsonl
python3 bench/compare_height_resize.py before.jsonl after.jsonl \
  --baseline-repeat before-repeat.jsonl --final-repeat after-repeat.jsonl
```

比較コマンドは条件相違、標本欠落・重複、全文ダイジェスト不一致、100倍条件未達で
失敗する。別環境で達成しなかった場合、その結果を除外してこの測定値へ置き換えない。

全体検証はREADMEのLinux開発依存を用意したうえで、既存ゲートをそのまま実行する。

```bash
scripts/verify.sh --full --part core
scripts/verify.sh --full --part widgets
git diff --check
git diff --stat 99fe59ceff82b660033278c53b0cacee70f35bf3
```

コード半減を目的にしていないため、コード量の比率は達成指標にしていない。
最後のコマンドでテスト・計測・証拠を含む正味の差分を再集計できる。

## 実行方法から得た改善

1. 古い性能計画をボトルネックの証拠にせず、現在の呼出し経路と履歴を確認した。
   pack命令の微調整ではなく、不要な全履歴再構築を外す実験を選び、実測で採用した。
2. オラクルの「選択文字列は無条件に不変」という前提が反例で破れた。
   入力を除外せず、追加空白行も含むVec全走査へ期待値を訂正し、旧版と新版を再評価した。
3. ベンチマークとCPU負荷の大きな検証を別時間帯にした。補助ケースの外れ値も残し、
   次の測定では壁時計の判定を維持したまま外側でCPU時間を観測する方法を試した。
4. 独立レビューで、変異検査中の並行編集により記録hashがずれる可能性を確認した。
   開始時のsource bytesをコピーとhashの両方に使う方式へ直し、7変異を再実行した。
5. 容量不足が近づいた際は、compiler停止とCargo lock取得を確認してから、再生成できる
   incremental cache・古い実行ファイル・完了済み実験のbuild cacheを整理した。
   ソースと証拠を保持して残りを実行し、中断や環境依存の失敗を成功扱いしなかった。
6. 計測器のhashだけでは過去版を再取得できないことが分かった。変更時にはソースの
   バイト列も保持する。今回、補助時計追加前の計測器を復元して保存し、
   記録hashとの完全一致を確認した。最初の整形前ソースの未保存は限界として残した。

## 限界

GUIフレーム全体、macOS/Waylandでの実操作、GPU描画の見た目、圧縮・worker待機を含む
全履歴状態の100倍を確認したものではない。公開・保存形式に変更はないが、実画面での
手動確認は別の証拠となる。大規模乱択も有限パターン列挙も、実装全体の形式証明ではない。
このセッションでは接続済みのX11/Wayland表示先を確認できず、native GUI操作は未実施
（[環境観測](height-only-resize/gui-environment.json)）。GUI一般が実行不能という主張ではない。
初回の共有snapshotケースの85.404 ms外れ値の原因は未確定として残す。

## 未確認事項の再開

通常のLinux/macOS環境で同じcommitの既存CIを実行し、ローカル環境で完走できなかった
widgetテストを確認する。表示先が使える環境ではNoaを起動し、同幅の高さ変更で
CJK折り返し、選択範囲、検索結果、copy-mode、画像位置を実画面で確認する。
これらは性能主ケースの判定とは別の未確認事項であり、自動テストの追加をもって
実画面確認を実施済みとは扱わない。
