# Agent Dashboard: 依頼の再利用と結果の引継ぎ

## 実装前に固定した範囲と評価基準

基準コミット: `142d09043201f8456990babd9406776e952225cd`。開始時の
`main` は未コミット変更なし。対象は Agent Dashboard と、その入力に使う
既存の ctl journal。ターミナル基盤、Board、Tasks、Discussion、Workflow、
Review、Verify、Repo Browser、Agent Usage の経路を調べたうえで、
「依頼を確認 → 結果と照合 → 次の作業へ引継ぎ」を今回の範囲とした。

想定ユーザーは複数の coding agent を運用する開発者。これは実装からの仮説であり、
利用頻度・操作時間・利用者満足度の計測結果ではない。

### リポジトリ全体との関係

| 既存の能力 | 主な利用経路 | Dashboard との関係・今回の判断 |
| --- | --- | --- |
| ターミナル・ペイン | `noa-app`、PTY、VT/grid、GPU描画 | エージェントが実際に動く実行基盤。描画・端末意味論の変更は不要 |
| エージェントの起動・送信・停止 | `+ctl`、`noa-ipc`、agent hook、journal | 依頼全文と状態がすでに存在。既存の認可・shell拒否・instance判定を再利用 |
| 状態確認と運用 | Dashboard の一覧、要対応、閉じたworker、詳細、統計・マップ・Timeline | 監視後に依頼を確認して次の作業へ進む経路を補う |
| 作業・実行の整理 | Tasks、Board、Workflow | 独立した永続タスク／実行モデルを持つ。Dashboard に同等の管理機構を増設しない |
| 議論・レビュー・検証 | Discussion、Competition、Review、Verify | 専用の入力・結果を持つ。今回の汎用引継ぎは参照用文書に留め、結果を自動で合格や具体的タスクとみなさない |
| 成果と作業ツリーの確認 | 結果ファイル、Repo Browser | 既存の安全な結果読込と差分への導線を活用。依頼・結果・実行情報を一緒に持ち出せるようにする |
| 利用状況の確認 | Agent Usage | 実測に基づく専用機能。Dashboard に根拠のない費用・ETAを増やさない |

README、機能一覧・feature map、各widgetとCLI/IPCの実装、関連テスト、TODOと
既存PRの利用経路を確認した。公開Issueの調査で今回の機能の利用頻度を裏付ける
データは得られていない。採用理由は既存データと実際の欠落経路に基づく。

### 現状と採用理由

- 一覧、要対応、構造化検索、終了済み worker、結果のプレビュー、送信、終了、
  Repo Browser への移動、統計・マップ・観測期間の Timeline は既存機能。
- ctl は依頼の全文を最大 64 KiB 保存するが、Dashboard は `text` の先頭行だけを
  使用し、`full`・完全性・記録時刻を捨てていた。
- 内部 Timeline ヘッダーが依頼の先頭に入るため、そのヘッダーが一覧の作業名に
  なり、別 run の識別子を再利用してしまうおそれがある。
- 送信欄は単一行で、複数行を貼り付けると改行が空白になっていた。
- 結果と画面末尾の個別コピーはあるが、元の依頼と成果をまとめた出力は未提供。

採用する能力は、依頼全文の確認・検索・コピー、編集可能な複数行下書き、
単一 worker の引継ぎ、同じ絞り込みに含まれる worker の一括レポート。
記録の読み取りと下書きの準備だけで agent を起動・再実行・送信しない。

### 受入条件（実装前に固定）

| ID | 条件 |
| --- | --- |
| AC1 | ctl の全文・短文・旧形式・欠落・不整合を区別し、完全性と記録日時を表示する |
| AC2 | raw キー・回答・空の送信を依頼として再利用せず、再 spawn で前の依頼を引き継がない |
| AC3 | 正規 Timeline ヘッダーだけを除去し、任意のユーザー本文・改行を保持する |
| AC4 | 一覧は短い要約のまま、`task:` と通常検索が保存された全文に一致する |
| AC5 | コピーは記録本文を保持し、完全性を確認できる依頼だけを再利用できる |
| AC6 | 複数行を編集・送信でき、通常の Enter は改行。単一行送信の操作は維持する |
| AC7 | 再利用だけでは送信せず、既存下書き・切断時の本文を保ち、instance と既存送信ガードを維持する |
| AC8 | 引継ぎは依頼・状態・出典・結果・読込失敗・切断を明示した Markdown としてプレビューできる |
| AC9 | 単一／絞り込み対象のレポートを作れ、closed worker も含め、範囲と上限を明示する |
| AC10 | プレビュー作成時の内容がコピー／保存まで固定され、ライブ更新や選択変更で混ざらない |
| AC11 | 明示保存だけが書込みを行い、キャンセル・既存ファイル・symlink・失敗を安全に扱う |
| AC12 | キーボード・IME・再描画・小さい画面を検証し、既存テストと全体ゲートの結果を正確に報告する |

### FVI の評価方法

FVI は主観的な設計・品質評価であり、利用者への効果の実測ではない。
重みは UVI 25%、FCI 25%、CEI 20%、UEI 15%、FRI 15%。
各軸を次の固定尺度で評価する。

| 点 | 判定基準 |
| ---: | --- |
| 0 | 対象の既存タスクを達成できない |
| 25 | 手作業・欠落・重大な制約が多く、開始から完了までつながらない |
| 50 | 基本経路はあるが、重要な条件や異常系に制約が残る |
| 75 | 主要な条件が接続され、具体的な受入条件で検証できる |
| 100 | 主要条件・異常系・実環境での利用まで検証され、対象軸に重大な未検証がない |

既存の「依頼／結果の確認と送信」経路の事前評価は UVI 75、FCI 50、
CEI 50、UEI 50、FRI 50、FVI **56.25**。
主要タスクに直結する一方、全文欠落・単一行入力・出力の断片化があり、
この環境での実行検証も不足しているためである。
新規の引継ぎ／一括レポートは実装前 **未提供** とし、0点に置き換えない。
ビルドや重要な受入試験が実行できない場合は、実装後の完成判定・FVIを保留する。

### 変更前の検証

| 項目 | 結果 |
| --- | --- |
| Git | clean、上記 commit |
| `scripts/verify.sh` | 成功（差分なしのため書式・依存境界・登録） |
| Dashboard 書式 | 成功 |
| Python helper tests | 33 成功、0 失敗 |
| Dashboard check / test / clippy / build | 外部依存のキャッシュ欠如でビルド前に停止。Rust tests 未実行 |
| `scripts/verify.sh --full` | 失敗。外部依存未取得、`appstreamcli` 不在 |
| Native GUI / agent CLI / GPU | 未検証 |
| 基準コミットの既存CI | [macOS core/widgets・Linux成功](https://github.com/simota/Noa/actions/runs/46253991833)。実装後の比較時に確認 |

検証用に Rust 1.92.0 を用意したが、共有ディスクの空きが一時 21 MiB に減少。
依存取得とビルドの可否を再確認し、実装後の結果を以下に追記する。

## 実装した経路

| 機能 | 種別 | 利用者ができること | 主な根拠・制約 |
| --- | --- | --- | --- |
| 記録された依頼の全文 | 拡張 | 一覧の要約を維持しながら本文・記録時刻・完全性を確認し、本文の後半を検索・コピーする | 既存 ctl journal の `full` を活用。古い不明な記録を完全な依頼として扱わない |
| 編集して再利用 | 新規 | 完全な依頼を送信欄へ移し、編集してから明示送信する | 既存下書きを保護。部分記録・閉じた worker・承認待ちでは再利用不可 |
| 複数行の入力 | 拡張 | 改行・段落を保って依頼や返信を編集する | Enter は改行、Command/Ctrl+Enter は送信。既存の単一行操作は維持 |
| 個別の引継ぎ | 新規 | 依頼、状態、親、実行場所、結果と出典を固定した Markdown として確認・コピー・保存する | 状態「終了」を成功とみなさず、未取得・切断・読込失敗・省略を明示 |
| 一覧の引継ぎ | 新規 | 現在の表示範囲と検索に一致する worker を、画面外のページも含めてまとめる | 最大50件、各本文・結果64 KiB、文書2 MiB。上限で未収録の件数を明示 |

### 既存機能との接続

`ctl journal → Live → Worker → 検索・詳細 → 編集可能な下書き → 既存の安全な send`
と、`Worker + 結果ファイル → 固定プレビュー → コピー／新規 Markdown 保存` を接続した。
ライブ更新、再描画、ウィンドウサイズの変更後もプレビューの本文・スクロール・
ボタンのフォーカスを維持する。開いている保存ダイアログは、その開始時点の文書を保存する。

レポートにも ctl 記録の出典、Dashboard送信・直接入力を含まないこと、
最新の依頼や結果との対応を自動確認していないことを明記する。

記録のコピーは原文を維持する。編集用の本文だけは CRLF・CR・Unicode の段落区切りを
LF へ、タブを空白4つへ整形し、表示する文字列と送信する文字列を一致させる。
複数行の貼り付けにはサーバーの bracketed-paste ガードを要求し、拒否時は下書きを返す。

結果ファイルは既存の no-follow・nonblocking な通常ファイル検証を再利用し、UI 外で
上限を付けて読む。保存はネイティブダイアログによる明示操作で、新規ファイルに限る。
既存ファイルと symlink を上書きせず、Unix の作成権限は0600とする。
Markdown は未信頼の内容を長さが動的なコードフェンスに閉じ込め、制御文字を可視化する。

### ローカルでの変更後検証

| 項目 | 結果 |
| --- | --- |
| 本番 `instruction.rs` の直接 Rust tests | 15成功、0失敗 |
| 本番 `handoff.rs` の直接 Rust tests | 21成功、0失敗 |
| Python helper tests | 33成功、0失敗 |
| workspace / Dashboard の `cargo fmt --check` | 成功 |
| `git diff --check` | 成功 |
| `scripts/verify.sh` | 書式・依存境界・登録は成功。Dashboard build は外部依存未取得で停止 |
| Dashboard check / test / clippy | offlineで各1回確認。`noa-gpui-core` 未取得のためコンパイル前に停止 |
| `scripts/verify.sh --full` | Rust系は依存未取得、AppStreamはツール不在で停止。全体成功とは扱わない |
| GUI / E2E / 実際の agent CLI / 性能 | 未検証 |

直接実行した36件は、UI・IPCを含む Dashboard 全体のテスト成功を意味しない。
追加したテストは82件。直接実行した36件以外に、UI・Live・モデル統合の46件を追加した。
既存テストは削除・skip・期待値緩和を行っていない。旧形式 `task` を検証する2件では、
新しい canned 本文を持たない条件を明示した。

全体CIの各実行結果・最終的な受入判定とFVIは
[PR #312 の Verification](https://github.com/simota/Noa/pull/312) に記録する。
この節の数値は上記のローカル測定であり、CIの結果と混同しない。
利用者の操作時間・満足度・実環境の性能は未測定であり、推測値を実測として報告しない。

### 受入条件と検証経路

| 条件 | 主な検証ファイル |
| --- | --- |
| AC1–3: 完全性、旧形式、raw/answer、spawn、Timelineヘッダー | `instruction.rs`、`live/tests/closed.rs` |
| AC4–7: 本文検索、原文コピー、再利用、複数行、ガード・下書き | `dashboard/tests/instructions.rs`、`fleet.rs`、`live/tests/actions.rs` |
| AC8–9: 個別／一覧、出典・省略、閉じたworker、結果読込 | `handoff.rs`、`dashboard/report.rs`、`dashboard/tests/handoff_flow.rs` |
| AC10–11: 文書固定、保存・取消・既存パスの保護 | `handoff.rs`、`dashboard/tests/handoff_flow.rs` |
| AC12: キーボード・IME・再描画・小さい画面・回帰 | `dashboard/tests/instructions.rs`、`dashboard/tests/handoff_flow.rs`、既存全体CI。実機目視は未検証 |

### 変更ファイルと目的

以下のパスは特記のないものは `widgets/agent-dashboard/src/` 配下。

| ファイル | 役割・変更目的 |
| --- | --- |
| `instruction.rs` | 記録本文と完全性、安全な再利用、内部ヘッダーの除去。純粋テスト15件 |
| `fleet.rs` | 本文を一覧向け正規化から分離し、本文の変化を更新検出に含める。2件追加 |
| `live/journal.rs` | journalから全文・日時・完全性を復元し、終了済みworkerにも保持 |
| `live.rs` | spawnの同一性を確認し、複数行の貼付にpaste-modeガードを要求 |
| `live/tests/actions.rs` | 拒否時の復帰と実RPCの送信オプション。2件追加 |
| `live/tests/closed.rs` | 完全・部分・旧記録、閉じたworker、spawn/instanceの分離。6件追加 |
| `dashboard/filter.rs` | 通常検索とtask指定で全文を利用 |
| `dashboard/drawer.rs` | 本文の出典・日時・完全性、コピー・再利用、複数行入力、引継ぎへの入口 |
| `dashboard/keymap.rs` | 単一行の操作を維持して複数行のEnterと明示送信を分離 |
| `dashboard/list.rs` | 現在の一覧範囲の引継ぎへの入口 |
| `dashboard/mod.rs` | 下書き・モーダル・IME・保存ダイアログ・再描画を既存の状態管理へ接続 |
| `handoff.rs` | 上限付きのMarkdown、UTF-8、出典、通常ファイル読込、保護付き新規保存。純粋テスト21件 |
| `dashboard/report.rs` | 選択したworkerと結果の取り込み、固定プレビュー、表示上限。7件追加 |
| `dashboard/report_flow.rs` | 非同期取り込み、コピー・保存、IME待機、再描画後の読書位置保持 |
| `dashboard/tests/instructions.rs` | 再利用・送信・下書き・検索・IMEの18件 |
| `dashboard/tests/handoff_flow.rs` | 個別／一括・文書固定・保存・modal・keyboard・resizeの11件 |
| `dashboard/tests/details.rs` | 旧taskだけの表示を検証する既存fixture2件を明示化。期待値は維持 |
| `dashboard/tests/mod.rs` | 新しいUIテストmoduleの登録 |
| `main.rs` | 新moduleとバックグラウンド完了時の描画通知を接続 |
| `/docs/FEATURES.md` | 利用手順・上限・出典と制約 |
| `/docs/feature-map.md` | 実装・受入テストへの経路 |
| `/CHANGELOG.md` | 利用可能になる能力と互換性上の説明 |
| `/docs/reports/agent-dashboard-feature-expansion-2026-11-29.md` | 固定した評価尺度、選定理由、検証範囲、未検証項目 |

## 見送った候補

- 自動 retry / spawn: 既存 CLI の ownership・worktree・run attribution を伴う。
  今回は編集可能な再利用を完成させる。
- Tasks 自動登録: Dashboard の結果は具体的な「次のアクション」とは限らない。
  Discussion の専用 handoff と重複する曖昧なタスクは作らない。
- 独立した比較画面・保存検索管理: まず既存の絞り込みと同じ report 形式を活用する。
- 永続 Timeline の新設: Board の既存機能と責務が重なる。
- ETA・費用の独自推定: 根拠がなく、Agent Usage の実測データと混同しやすい。
