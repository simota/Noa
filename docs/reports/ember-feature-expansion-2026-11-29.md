# Ember 機能拡張の評価記録

## 対象と調査範囲

基準コミットは `81b97246618b11ec2e9b93cff2c86dc6be42e056`（v0.9.25）。
作業開始時の checkout に未コミット変更はなかった。
README、機能マップ、各 crate と widget の入口、Ember の全レイヤー、
Tasks / Workflow / Scaffold / Review / Verify の引継ぎ経路を確認した。
全ファイルの逐行レビューや、全機能の実機操作を実施したという意味ではない。

Noa はターミナル、制御 API、エージェント用ペイン、専門 widget を備える。
Ember は個人・プロジェクト別の会話、明示的な記憶、文書・調査・変更依頼、
成果物の保存、停止、Workflow の未開始フォームへの引継ぎを提供する。
Tasks のタスク管理、Workflow の計画・実行、Review / Verify の証跡管理は
既に別の widget にあるため、Ember 内に同等の画面を追加しない。

利用分析データは得ていない。以下の利用価値は、実装と主要フローから導いた
仮説であり、利用率や作業時間の改善を実測した結果ではない。

## 実装前に固定した評価基準

評価対象は Ember の「相談・依頼 → 結果確認 → 再利用」の流れ。
リポジトリ全体の機能数を点数に置き換えない。

主要タスクを次の9個に固定する。最初の5個は変更前から提供されている。

1. 範囲を選んで会話し、明示保存した記憶を利用する。
2. 独立した文書を作成し、成果物を読む。
3. 共有資料を調査し、結果を読む。
4. Git の隔離 worktree で変更を依頼する。
5. 完了した依頼を Workflow の未開始フォームへ渡す。
6. 通常画面で60件より古い会話を探し、全文を読む。
7. 終了した依頼を、当時の入力資料を保って編集・再依頼する。
8. 保存した結果を明示入力として、改訂・追加調査・次の会話を始める。
9. 変更された本文と新規ファイルを Ember 内で確認する。

必須の受入条件は以下の16個。1〜7は既存の保護、8〜16は今回の拡張。
自動検証の達成と、native GUI・実エージェントを使った実機確認は別に報告する。

| ID | 受入条件 |
|---|---|
| AC1 | 会話・資料・記憶が scope を越えて混入しない |
| AC2 | 依頼と成果物の保存、再読込、整合性検査が動作する |
| AC3 | 同じ受付IDの再確認で依頼が重複しない |
| AC4 | 停止・再起動後の未確定な実行を自動再送しない |
| AC5 | 元checkout、worktree所有権、held変更の排他を維持する |
| AC6 | 更新・検索・画面切替で編集中の本文とIMEを破棄しない |
| AC7 | 容量上限・破損・保存失敗を明示し、成功と偽らない |
| AC8 | scope内の全保存メッセージを検索し、60件単位で遡れる |
| AC9 | 依頼を本文・回答・エラー・成果物名で検索し、状態/保管条件を組み合わせる |
| AC10 | 終了した依頼を編集可能な下書きへ戻し、明示送信で別runを作る |
| AC11 | 再利用する添付は元の凍結内容を保ち、元ファイルを読み直さない |
| AC12 | 完了した結果を全文・由来・digest付きの明示入力にし、通常履歴の件数制限に依存しない |
| AC13 | 再利用元が削除された、scopeが変わった、内容が破損した場合は開始しない |
| AC14 | 所有する終了済み変更のbaseとの差分と未追跡テキストを読み取り専用で確認できる |
| AC15 | 差分表示が外部diff/textconv/filterを実行せず、リンク・特殊ファイル・過大出力を安全に扱う |
| AC16 | 会話から変更へ委譲すると、検証済みの凍結資料と明示参照を同じscopeに引き継ぐ |

FVI はユーザー指定の式で計算する。

`FVI = .25 UVI + .25 FCI + .20 CEI + .15 UEI + .15 FRI`

点数は実測ではなく、この対象フローに対する評価者の判断。
各項目の0は未成立、25は断片的、50は基本の正常系、75は主要フローと異常系を
カバー、100は全受入条件とnative実機体験を確認できた状態、とする。
新規機能の変更前は0点にせず「未提供」とする。

| 指標 | 評価の中心 | 変更前の主観評価 |
|---|---|---:|
| UVI | 主要9タスクへの貢献、実コードで確認した欠落の解消 | 70 |
| FCI | AC1〜16、必要なUI/API/保存/異常系の接続 | 75 |
| CEI | 既存5タスクに加え、6〜9を達成できるか | 50 |
| UEI | 探索・下書き・確認・回復の導線、入力保持 | 55 |
| FRI | 自動テスト、整合性、scope/権限制約、実機確認 | 80 |
| FVI | 上記の加重平均 | 66.50 |

操作時間、クリック数、利用率、スループットの改善値は未測定。
完成後も測定していない値を推定で埋めない。

## 機能選定

| 候補 | 必要性・価値 | 実装方針 |
|---|---|---|
| 過去履歴と依頼の検索 | 800メッセージを保存できるが通常画面は直近60件のみ | 既存View上でscope限定検索・ページング。新DB不要 |
| 依頼の編集再利用 | 失敗・停止後に目的と資料を再構成する負担がある | 元runを変えず、凍結入力付きの新しい下書きにする |
| 結果から追加依頼 | 自動文脈は12run/96 KiBで、古い/長い結果の入力を保証しない | serviceが出典とdigestを確認し、指示と別の明示入力として保存 |
| 実差分の閲覧 | 変更は作れるが画面にはstat概要しかない | 所有worktreeの読み取り専用プレビュー |
| 委譲先へ資料を引継ぐ | 会話に添えた仕様書がT2の入力へ接続されていない | 検証済みsnapshotをコピー。元ファイルの再読込なし |

Workflow実行の逆リンクは価値のある次候補。ただし現契約は未開始フォームへの
引継ぎであり、2つのサービスの出自・実行・結果の永続契約を設計する必要がある。
今回の変更で開始済みとみなしたり、既存runへ自動的に関連付けたりしない。
自動再送、自動記憶、定期実行、独自タスクボード、自動push/mergeは採用しない。

## ベースライン検証

- `cargo test --manifest-path widgets/ember/Cargo.toml --locked --no-default-features`:
  139 passed / 0 failed / 0 ignored。
- workspace と Ember の `cargo fmt --check`: 成功。
- widget registration checker: 34 sources / 12 widgets、一致。
- Linuxの作業環境には当初RustとGUI開発用ライブラリがなかったため、
  検証環境を作業領域内に準備。依存定義・lockfileは変更しない。
- 基準コミットの別worktreeで `scripts/verify.sh --full` を実行した。
  Rustテストは 5,321成功 / 2失敗 / 28既存ignore。
  失敗は Scaffold と Ember の各1件で、作業環境の祖先ディレクトリをGitと
  誤認するテストだった。workspaceの4,271件、clippy、build、他widgetの
  build、Python検証、Linuxデスクトップ定義は成功。
  Emberの既存失敗は今回のproject判定の修正で解消した。Scaffoldは変更しない。

## 実装した能力

| 機能 | 種別 | 可能になったこと | 接続範囲 |
|---|---|---|---|
| 会話の全履歴探索 | 拡張 | 選択scopeの保存済み全文を検索し、60件ずつ過去・次・最新へ移動 | UI、検索結果キャッシュ、ページ位置、保存済みmessage |
| 依頼・結果の検索 | 拡張 | 依頼文・回答・エラー・成果物名を検索し、状態・保管済み条件を併用 | Activity、既存run/成果物メタデータ |
| 依頼を編集して再利用 | 新規 | 終了済み依頼の目的・当時の資料を下書きへ戻し、編集して別runとして送信 | UI、PrepareReuse、StartFromRun、context、永続化 |
| 結果から次の依頼 | 新規 | 古い／長い結果を全文と由来付きの明示入力にし、文書の改訂・追加調査・会話へつなぐ | UI、成果物digest検証、明示参照、agent入力、永続化 |
| 実際の変更差分 | 拡張 | 作成時baseと現在の所有worktreeを比較し、追跡差分と新規テキストを読む | UI、専用client worker、service worker、Git／ファイル読取 |
| 会話から変更への資料引継ぎ | 完成 | 会話に付けた凍結資料と明示結果を、委譲先の変更依頼へ引き継ぐ | 会話完了、delegate、T2 context、整合性検証 |

これらはUIだけの追加ではなく、サービスへの受付・入力構成・保存・再読込まで
接続している。元依頼の直接上書き、自動再送、元worktreeへの自動追記は行わない。
「完成」は下記の自動検証範囲での実装完了を表し、実エージェントを含む本番受入を
完了したという意味ではない。

### 使い方

1. **会話**の検索欄に語を入れて検索する。複数語はAND、日本語と英字の
   大文字・小文字を区別しない検索に対応する。「前の60件」「次の60件」
   「最新へ」で保存済み履歴を移動できる。
2. 終了した依頼の **依頼を編集して再利用** を選び、目的を編集する。
   **参照内容を確認** で保存資料を確認してから送信する。元ファイルを
   変更・削除していても、当時保存した内容を使う。
3. 完了した回答・成果物の **この結果で依頼** を選び、追加の指示を入力する。
   元の結果は現在の指示と分離され、全文・出典run・digest付きで新依頼へ入る。
   **利用を解除** は編集中の本文を残して参照だけを外す。
4. 終了済みの変更依頼の **差分を確認** から、実際のworktreeを確認する。
   元checkoutへの適用やコミットは行わない。

依頼の再利用は当時の添付と既存の明示参照を継承する。結果からの依頼は選んだ
結果を継承し、元の添付は自動継承しない。再利用時のagent設定・明示保存した
記憶は現在の値を使う。過去の全会話を再現する
「完全リプレイ」ではない。変更依頼として送信すると現在のHEADから別worktreeを
作る。元の変更報告を参照しただけでは元worktreeの続きを自動実行しない。

### リポジトリ全体との役割分担

| 領域 | 確認した役割・利用経路 | 今回の関係 |
|---|---|---|
| Noa本体・制御API | ターミナル、pane、agent実行・状態取得、widget起動 | 既存pane実行・認可経路を維持 |
| Ember | scope会話、明示記憶、文書・調査・変更、成果物、停止 | 結果を探して次の依頼へつなぐ経路を拡張 |
| Tasks | 作業項目・状態の管理 | 重複するタスク管理画面を追加しない |
| Workflow | 計画・実行、引継ぎフォーム | 未開始フォームへの既存handoffを維持 |
| Review / Verify | 変更のレビューと検証証跡 | agent報告やdigestを承認証跡として扱わない |
| Scaffold | プロジェクトの初期準備 | 変更対象外。全体gateで回帰確認 |

## 受入条件の確認

以下はコード・単体／統合テストによる確認であり、実エージェント・native操作を
通した利用者テストではない。AC1のscope分離は既存仕様に従い、個人scopeへ
明示保存した記憶をprojectでも利用する設計を維持する。AC13は**最初の受付時**の
再検証を指す。受付済みの派生runは独立した凍結コピーを持ち、元runの削除後も
利用できる。同じ受付IDの再確認も既存receiptに従う。

| 条件 | 確認した経路・代表的な検証 |
|---|---|
| AC1 | scope限定検索、projectをまたぐ送信拒否、contextの既存memory選択 |
| AC2 | Storeの世代・hash検証、reuse_flowsの保存再読込・元run削除後の参照維持 |
| AC3 | receipt再確認と同一IDの重複実行防止。再起動後も同一run |
| AC4 | 未確定実行の自動再送なし、heldの再利用拒否、明示送信、既存停止・再起動テスト |
| AC5 | 一時Gitの元checkout不変、所有worktree検査、held排他、別repository拒否 |
| AC6 | 検索・更新・準備／受付応答中の本文・IME・種類・参照の変更保持 |
| AC7 | 添付・文脈上限の受付前拒否、破損成果物拒否、保存失敗の既存検証 |
| AC8 | 古い日本語メッセージの検索、scope境界、60件ページ、新着時の位置維持 |
| AC9 | Activity全文検索、状態・保管済みフィルターの組合せ |
| AC10 | 読取専用の準備、下書き編集、明示送信、新run ID、元run保持 |
| AC11 | 原本の変更・削除後も凍結資料一致、新資料との重複／合計上限 |
| AC12 | 13件前の120 KiB結果を全文参照、12件の自動文脈上限から独立、由来保存 |
| AC13 | 下書き準備後の元run削除・scope変更・成果物破損を受付前に拒否 |
| AC14 | 実Gitのstaged／unstaged／新規テキスト、HEAD移動、所有・終了状態確認 |
| AC15 | external diff／textconv不実行、filter設定拒否、リンク・binary・容量制限、promisor拒否 |
| AC16 | 委譲先の凍結資料・明示参照一致、context変更時の遅い委譲拒否 |

## 機能価値の比較

| 指標 | 変更前 | 変更後 | 変化・評価の意味 |
|---|---:|---:|---|
| 固定した主要タスクの提供経路 | 5 / 9 | 9 / 9 | +4。コードと自動検証の範囲。実機のタスク達成率ではない |
| 固定した受入条件の実装・自動確認 | 7 / 16 | 16 / 16 | 43.75% → 100%。下記の実機／通信未検証を含めた合格率ではない |
| 対象フロー全体のFVI | 66.50 | 85.25 | +18.75 pt。評価者の主観値 |
| 選定した重要な未完成接続 | 1 | 0 | 会話の凍結資料・明示参照から変更依頼への接続を完成 |
| 操作時間・クリック数・実ユーザー成功率 | 未測定 | 未測定 | 改善率を推定しない |

既存の「相談・依頼 → 結果確認 → 再利用」という同じ対象フローを、固定した
基準で比較した。既存5機能だけの点数ではなく、未提供だったタスクを含む
体験全体の評価である。

| 指標 | 変更前 | 変更後 | 判断の根拠 |
|---|---:|---:|---|
| UVI | 70 | 85 | コードで確認した4つの利用上の欠落と資料引継ぎを解消。利用分析は未実施 |
| FCI | 75 | 85 | UI／API／入力／保存／異常系を接続。実機受入と実ソケット経路は未確認 |
| CEI | 50 | 90 | 固定9タスクすべてに提供経路がある。worktree継続・Workflow戻りリンクは対象外 |
| UEI | 55 | 80 | 検索・参照確認・下書き保持・明示送信を統合。操作時間や支援技術の実機評価なし |
| FRI | 80 | 85 | 実Git、保存破損、非同期競合、容量、由来・権限制約を検証。全体gateの未解決事項を明示 |
| FVI | 66.50 | 85.25 | 0.25×UVI + 0.25×FCI + 0.20×CEI + 0.15×UEI + 0.15×FRI |

新規機能の変更前は「未提供」。以下も主観評価で、実測した満足度ではない。

| 新規機能 | 変更前 | UVI | FCI | CEI | UEI | FRI | 実装後FVI |
|---|---|---:|---:|---:|---:|---:|---:|
| 編集可能な再依頼 | 未提供 | 90 | 85 | 90 | 85 | 85 | 87.25 |
| 結果の明示参照による追加依頼 | 未提供 | 90 | 85 | 90 | 85 | 85 | 87.25 |

検索と差分表示は既存の履歴・変更機能の拡張として上のフロー比較に含めた。
16条件の確認割合とFCIの主観点数は別の指標である。

## 品質保証結果

最終の `scripts/verify.sh --full` は **`verify: FAILED: scaffold ember`**。
全体gateがgreenになったとは報告しない。変更前と同じ環境で比較した。

| 検証 | 結果 |
|---|---|
| workspace全テスト | **4,271成功／0失敗／25既存ignore** |
| Tasks / Workflow / Agent Usage / Widget Host | **769成功／0失敗／3既存ignore** |
| Scaffold | **83成功／1失敗**。変更前から同じGit祖先判定テストが失敗 |
| Ember library | **174成功／0失敗** |
| Ember native bin | **76成功／1失敗**。UnixListener::bindが環境からEPERMで拒否 |
| 全体gateのRust集計 | **5,373成功／2失敗／28既存ignore**。再実行分を加算しない |
| gateで未到達になったEmber統合テストを別実行 | native snapshot **3成功**、公開service利用シナリオ **7成功**、失敗0 |
| Ember全体の重複なし集計 | **260成功／1失敗／0ignore**（library174＋bin76＋統合10） |
| no-default-featuresのEmber | **181成功／0失敗**（library174＋公開service7）。上の成功数と重複する |
| UI状態・レイアウト | **60成功／0失敗**。全native bin77件の部分集合で、別に足さない |
| Pythonのhook／skill install／registration | **33成功／0失敗**（6＋9＋18） |
| 型検査・build | workspace、全12widgetのbuild／全target buildが成功 |
| Lint | workspace全targetとEmber全targetのClippy `-D warnings` が成功 |
| format／整合 | workspaceとEmberのfmt、dependency boundaries、widget registration、diff checkが成功 |
| Linux配布定義 | desktop-file-validate、AppStream検証が成功 |
| 視覚確認 | native headless PNG 6枚を実見。720×640／1120×780、差分本文も確認 |
| 実機E2E | **未検証**。Noa＋実agent、macOS GUI、マウス・キーボード・IME・支援技術の実機操作 |
| 性能 | 反応時間／CPU／メモリ／実GPUの前後比較は**未測定**。worker上限とUI操作を妨げない状態遷移はテストで確認 |

`Tasks / Workflow / Agent Usage / Widget Host` は414＋150＋156＋49件。
全体gateに、そこで未到達だった統合10件を重複なしで含めると、Rustは
**5,383成功／2失敗／28既存ignore**。新しいignoreやテスト削除はない。
macOS専用widgetのテストはLinuxでは実行対象外で、buildだけを確認した。
既存GPUテストはadapterがなければ早期終了し得るため、実GPU確認済みとはしない。

### 残る2件の詳細

1. `gitread::tests::the_root_is_the_nearest_ancestor_with_git`（Scaffold）:
   一時フォルダの祖先にある作業環境のGitマーカーを拾い、期待したフォルダと
   異なるrootを返す。未変更の基準commitでも同じ失敗を再現。Scaffoldは対象外で
   修正していない。Ember側の同種の既存失敗は実在するGit HEADの確認で解消した。
2. `ui::feed::tests::a_slow_diff_does_not_queue_ahead_of_cancel_reconnect_or_send`:
   fake serverの `UnixListener::bind` が `Operation not permitted` で失敗。
   この環境で実UnixSocketを作れないため、Feedを通した通信の結合確認は未完了。
   同じproduction workerのchannelテスト、UI応答競合、service側の
   `UnixStream::pair`によるworker／返信テストは成功している。
   実ソケットのテストは削除・skip・ignoreせず残した。

### 再現コマンド

CIと同じRust 1.92.0、必要なGUI開発ライブラリがある環境で実行する。
Linuxでは実UnixSocketを作成できる環境、macOSでは追加のnative確認が必要。

```sh
scripts/verify.sh --full
cargo clippy --manifest-path widgets/ember/Cargo.toml --locked --all-targets -- -D warnings
cargo fmt --manifest-path widgets/ember/Cargo.toml -- --check
cargo test --manifest-path widgets/ember/Cargo.toml --locked --no-default-features
cargo test --manifest-path widgets/ember/Cargo.toml --locked --test native_snapshots --test reuse_flows
```

今回のLinux環境には当初Rust／GUI開発ライブラリがなかったため、公式配布物と
Debianパッケージから作業領域内に検証用runtimeを用意した。プロジェクトの
依存定義やlockfileは変更していない。実agentの認証・外部サービス・本番データを
利用した検証は行っていない。

### セキュリティ・互換性と制約

- 現在の指示と資料／過去結果を別フィールドにする。報告本文は追加の実行権限でも
  Review／Verifyの合格証拠でもない。digestは保存整合性を確認する。
- 個人／projectの既存scope、同一ユーザーのUnixSocket、T0/T1/T2の既存制約、
  元checkoutの変更検出、worktree所有権とheld排他を維持。既存仕様どおりT2は
  OS sandboxによる閉じ込めではなく、元checkout・共有Git領域の変更を事後検出する。
  repository外一般への書込みは検出対象外。T0／T1の強制力にもagentごとの差がある。
  既存の制約は [Emberの権限説明](../EMBER.md#tiers-and-what-each-may-do) を参照。
- プロトコルは3→4。版が違うUI／serviceは明示的に拒否するため、更新後は
  Ember／Noaを再起動する。schemaは2を維持し、既存v1／v2保存内容を新実装で
  読み込める。新しい参照・由来を保存したデータを旧binaryで読む互換性はない。
- 検索対象は保存済み全件。既存の800メッセージ／200依頼／32 MiB保存上限は維持。
- 添付は最大8件、単体128 KiB、合計256 KiB。新しい目的・記憶・履歴・JSON表現を
  含む入力全体は512 KiB。参照結果が収まらない場合は全文を黙って切り詰めず拒否。
- 元runを削除しても、既に明示再利用した別runのコピーは残る。派生run側の削除も
  必要になる。未受付の下書きから削除済みsourceを再利用することはできない。
- 差分表示は作成時base対**現在**のworktree。完了時の保存snapshotではない。
  追跡差分256 KiB、全体512 KiB、新規100件×各64 KiBまで。省略理由を表示する。
  バイナリ、非UTF-8の新規本文、リンク、特殊ファイルは本文表示対象外。
- Git filter／submodule／partial clone・promisor設定のあるrepoは差分表示を拒否。
  外部diff／textconv／hook／fsmonitorと暗黙object取得を避ける。
- 差分workerはUIごとに1件、serviceで2件まで。Git待ちや返信書込みをstate writer
  から分離し、削除／scope移動後の古い応答は画面へ反映しない。
- repository識別は保存されたtop／common_dir／subdirのパスで行う。同じ絶対パスで
  別repoを再初期化した場合まで識別する永続fingerprintは既存設計にない。
- 依存関係、lockfile、vendor、gate、CI、AGENTS、公開・署名設定は変更しない。

## 変更ファイル

基準はv0.9.25。表のパスはrepository rootからの相対パス。

| ファイル | 変更・目的 | 主な検証 |
|---|---|---|
| `widgets/ember/src/model.rs` | 参照・由来・新request／command、protocol4、全project runのrepo記録 | model、旧保存読込、protocol、reuse_flows |
| `widgets/ember/src/context.rs` | 明示結果を現在指示と分離、通常historyへの重複投入防止 | context、長文／古い結果の統合テスト |
| `widgets/ember/src/reuse.rs`（新規） | 読取専用準備、凍結資料・成果物・scope検証 | 14単体テスト、7公開APIシナリオ |
| `widgets/ember/src/service.rs` | 再受付・保存・委譲・repo再照合・差分worker接続 | service、reuse_flows、停止・receipt回帰 |
| `widgets/ember/src/client.rs` | 型付きprepare／diff API、差分専用待機時間 | protocol、Feed、socket制限を別記 |
| `widgets/ember/src/preview_job.rs`（新規） | 差分処理と返信をactor外へ、返信前のrun再検証 | UnixStream::pairの6テスト |
| `widgets/ember/src/agent/change_preview.rs`（新規） | 所有worktreeの実差分と新規本文、安全な制限 | 一時Gitを使う11テスト |
| `widgets/ember/src/agent/mod.rs` | 差分module登録 | build／clippy |
| `widgets/ember/src/lib.rs` | 再利用と差分workerの登録 | native／no-default build |
| `widgets/ember/src/ui/discovery.rs`（新規） | scope内全文検索・ページ基準・結果キャッシュ | 古い履歴、日本語、フィルター、新着競合 |
| `widgets/ember/src/ui/reuse.rs`（新規） | 下書き・参照確認・解除・非同期競合防護 | 準備中／受付待ち編集、種別変更、IME |
| `widgets/ember/src/ui/feed.rs` | client接続と最大1件の差分worker | worker channel、失敗／回復、実socket未検証 |
| `widgets/ember/src/ui/mod.rs` | 新Action、受付結果、scope／preview整合、Git判定 | UI状態遷移、既存project判定の回帰 |
| `widgets/ember/src/ui/thread.rs` | 履歴ページと会話の再利用導線 | UI検索・ページ・描画 |
| `widgets/ember/src/ui/runcard.rs` | 再依頼／結果参照／差分ボタン、由来 | UI受入・描画 |
| `widgets/ember/src/ui/views.rs` | 検索欄、ページ操作、参照パネル | 720×640／1120×780レイアウト |
| `widgets/ember/src/ui/tests.rs` | 新機能受入・異常系・描画fixture | UI60テスト、PNG実見 |
| `widgets/ember/tests/reuse_flows.rs`（新規） | service公開APIから始まる利用シナリオ | 7統合テスト、保存再読込・一時Git |
| `docs/EMBER.md` | 利用方法、制約、protocol／保存互換性 | 実装と照合 |
| `docs/FEATURES.md` | Emberの利用可能な能力を更新 | feature-mapと照合 |
| `docs/feature-map.md` | 新入口・ロジック・テストへの経路 | 実ファイルと照合 |
| `CHANGELOG.md` | Unreleasedの利用者向け変更 | 変更範囲と照合 |
| `docs/reports/ember-feature-expansion-2026-11-29.md`（本書） | 固定基準、前後比較、QAと制約 | ログと独立レビューで照合 |
| `docs/reports/ember-ui/`（PNG） | 実装UIをheadless描画したレビュー用画像 | 各画像を目視確認。実データ／実エージェントではない |

## 画面の確認資料

以下はテスト用の架空データを、実装されたnative UIのheadless rendererで
描画した画像。1120×780と720×640の両方を確認し、検索・参照・送信操作が
重ならず配置されることを確認した。PNGは表示内容を変えず可逆圧縮した。
実エージェントの成果や実機でのマウス／IME操作の証拠ではない。

- [全履歴検索（1120×780）](ember-ui/history-search.png)
- [結果を使う下書き（720×640）](ember-ui/request-reuse-compact.png)
- [差分表示（1120×780、表示確認用サンプル）](ember-ui/change-preview.png)

## 継続候補と今回追加しなかったもの

| 候補 | ユーザー価値・必要性 | 実装可能性／今回の判断 |
|---|---|---|
| WorkflowからEmberへ実行結果を返すリンク | 委譲後の結果を会話へ戻し、追跡できる | 高い次候補。originと結果の永続契約を両serviceで設計し、二重受付・削除を含む統合検証が必要 |
| 元worktreeでの継続修正 | 差分確認後の修正依頼を連続して進める | 有用だが所有・base・guard再取得、未確定pane排他の設計が必要。今回は新worktree作成を明示し、既存Workflow導線を維持 |
| 検索条件の保存・独立タスクボード | 反復利用の可能性はある | 利用データがなくTasksとの重複も大きい。基本探索を使った後の要求を見て判断 |
| 自動再送・自動pane再接続 | 障害後の操作を減らせる可能性 | 未確定実行の二重実行、非永続のguard証跡との衝突があるため追加しない |
| 自動記憶・定期実行・外部API復活 | 別の利用シナリオ | 明示選択と既存pane agentの設計から逸脱し、今回の欠落を解決しない |
| 自動commit／push／merge | 操作数は減る | 確認・公開の境界を変えるため追加しない。差分表示は確認までに限定 |

追加機能は上記の具体的な利用経路へ限定した。残候補は、既存機能と重複するか、
別service／実agentを含む安全な契約・検証が必要であるため、この変更へ混在させない。
GitHubへのpush／PR作成／mergeは実施していない。
