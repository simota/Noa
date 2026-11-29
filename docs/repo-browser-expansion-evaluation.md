# Repo Browser 機能拡充・検証レポート

## 対象と評価の前提

本書の点数・受入条件の集計は、PR 作成前のローカル検証時点の記録である。
その後のプラットフォーム別 CI の結果と修正は [PR #314](https://github.com/simota/Noa/pull/314) を参照する。

- 対象: Repo Browser と、それに接続する Git・Noa IPC・通常メニューの起動経路。
- 改善前: `142d09043201f8456990babd9406776e952225cd`。初回 checkout は未コミット変更なし。
- 作業ブランチ: `feat/repo-browser-review-context`。
- 実装前に機能一覧、12 の主要タスク、14 の受入条件、FVI の評価基準を固定した。
- 比較用の元 Git/model ソースと検証ログは作業環境に保持。比較用 worktree は容量確保のため削除した。
- 利用データによる効果測定はない。確認した Issue/PR に今回と一致する未解決要求は見つからず、機能の必要性はコードと主要フローからの仮説である。

**実装は接続済みだが、ネイティブ UI と製品全体の検証が残るため、ユーザーが定義した全面的な完成判定には達していない。**

## A. プロダクト理解と採用した機能

Noa はターミナルと coding agent の worker pane を組み合わせる。Repo Browser は、
複数リポジトリ・worktree の変更を読み、根拠を引用して agent への指示を組み立てる場所である。
README、feature map、IPC、ウィジェット間の起動経路、実コード、既存テストを横断して調べた。

| 既存の仕組み | ユーザーが行うこと | 今回の接続・拡張 |
| --- | --- | --- |
| Noa pane / IPC / Agent Dashboard | worker の作業場所を選び、その変更を確認する | 通常メニューも作業ディレクトリを渡し、切断中は Git のローカル閲覧へ移る |
| Git / 全 worktree 一覧 | 未ステージ・ステージ済み・ブランチ差分を読む | リポジトリごとに比較元を選択し、全関連結果を同じ SHA にそろえる |
| コミット一覧 / マージ予測 | 変更の履歴と統合時の衝突を調べる | 比較元を共有し、ローカル閲覧でも内容を取得する |
| フィルタ / 差分 / 引用 composer | 関連ファイルを絞り、複数箇所を指示にまとめる | ファイル単位の条件を追加し、比較元名・SHA を引用に残す |
| Tasks / Review / Verify / Discussion / Workflow | タスク管理、レビュー、検証、議論、開発手順を進める | 専用機能は維持し、Repo Browser への重複実装を避ける |

### 採用順位と根拠

| 順位 | 対象ユーザー・目的 | 確認した不足 | 必要な実装・受入条件 |
| --- | --- | --- | --- |
| 1 | develop / release / 別 feature branch を基準にレビューする開発者 | 自動選択された main / master / origin/HEAD 以外を選べない | 比較元選択、CLI、解決済み SHA の共有、誤った ref の明示エラー |
| 2 | 複数 worktree の関連ファイルだけをレビューする開発者 | 一般語検索は worktree 全体を残し、ファイル条件を組み合わせられない | path / status / 除外、同じファイルに対する AND、既存条件との合成 |
| 3 | Noa の再起動中・server 無効時にも変更を読む開発者 | 切断時は `--worktree` があっても空表示になる | ローカル Git 閲覧、更新、履歴、マージ予測、pane 操作の制限、再接続 |

いずれも主要フローの明確な制約を解消し、既存の Git・一覧・差分・引用・IPC を再利用できる。
UI、backend、状態管理を横断する変更を実施した。依存関係・Cargo.lock・CI/gate は変更していない。既存 CLI / IPC の互換性を維持する。

## B. 実装した能力

| 機能 | 種別 | 新たに可能な操作・改善 | 現時点の状態 |
| --- | --- | --- | --- |
| リポジトリごとの比較元 | 拡張 | local / remote tracking branch / tag / commit を基準に変更を読む。別リポジトリの選択は独立 | UI・CLI・Git 接続済み。native UI 検証待ち |
| 一貫した比較結果 | 拡張 | ファイル一覧・選択中の差分・コミット・マージ予測で同じ base SHA を使う | 実 Git と worker loop の検証成功 |
| 比較元付き引用 | 拡張 | 引用に比較元名と短縮 SHA を残し、古い結果の混入を防ぐ | 実装・回帰テスト追加済み。UI テスト未実行 |
| ファイル単位フィルタ | 拡張 | `path:src/ status:M -path:generated/` のように条件を合成 | model テスト成功。native 入力操作未検証 |
| ローカル閲覧 | 新規 | Noa 未接続でも全 worktree・3 差分モード・履歴・マージ予測・引用・更新を使う | Git / live 検証成功。引用を含む UI 検証待ち |
| 再接続・対象削除からの復旧 | 完成度向上 | pane 情報を復元し、削除済み worker の代わりに残存 checkout を使う。再試行期限を過ぎても、次の接続試行前に待機中の操作を 1 件処理する | worker loop / 実 IPC / 境界条件の検証成功。native 操作は未検証 |
| 通常メニューとの連携 | 連携強化 | フォーカス中の cwd を共通の `--repo=PATH` で渡す。既存 `--worktree=PATH` も使える | helper・CLI 解析・登録チェック成功。実メニュー操作未検証 |

### 具体的な操作例

```sh
cargo run --manifest-path widgets/repo-browser/Cargo.toml -- \
  --worktree=/path/to/repo --base=refs/heads/develop
```

フィルタ欄では `path:src/`、`status:M`、`-path:generated/` を追加する。
比較元メニューは完全 ref を保持し、local / `remote:` / `tag:` を区別して表示する。
`--base` は検出した各リポジトリの初期値で、ウィンドウ内から個別に上書きできる。

## C. 改善前後の評価

### 実装前に固定した 12 の主要タスク

1. ペインのないものを含めて repository / worktree を一覧する。
2. 未ステージ・未追跡の変更を読む。
3. ステージ済みの変更を読む。
4. 自動選択した比較元に対するブランチ差分を読む。
5. 最新 50 件の範囲でブランチのコミットとその差分を読む。
6. マージ衝突予測と衝突マーカーを読む。
7. 複数箇所の引用をまとめて agent に渡す。
8. worktree の pane を選択・フォーカスし、その出力を読む。
9. 選択した worktree の shell / editor を開く。
10. develop、release、tag、指定 commit を基準にレビューする。
11. path / status / 除外を組み合わせ、該当ファイルだけをレビューする。
12. Noa 未接続でも指定したローカル repository を読み、更新する。

改善前は 1〜9、改善後のコードには 1〜12 の経路がある。
**9 → 12 はソース上の能力の棚卸しであり、デスクトップで完了したタスク数の実測ではない。**

| 指標 | 改善前 | 改善後 | 判定 |
| --- | --- | --- | --- |
| 固定した主要タスクの実装経路 | 9 / 12 | 12 / 12 | 3 つの主要シナリオを追加。native E2E は未検証 |
| Git / model テスト | 50 成功・0 失敗 | 76 成功・0 失敗 | 同じモジュール範囲。改善後は下記 Cargo harness に含む |
| 全受入条件の E2E 充足率 | 未測定 | 未測定 | 単体・統合テストの成功数で代替しない |
| 固定 14 条件の実行証拠 | この基準での実行集計なし | 確認済み 10、一部 3、未検証 1 | 全製品の完成率・テスト合格率ではない |
| 主要タスクの時間・操作回数 | 未測定 | 未測定 | 効率改善を定量実証したとは扱わない |
| 未完成の重要機能 | 今回の 3 シナリオは未提供 | 3 シナリオを実装、製品全体の完成確認待ち | 未検証を「完成」に数えない |

### FVI: 実装前に固定した評価基準

FVI は設計レビューによる主観評価であり、実測の事業効果・利用者評価ではない。
基準は前後共通で、0 = 利用不能、25 = 試作、50 = 主要シナリオに欠落、
75 = 制約を明示した一貫した対応、100 = 実デスクトップ・利用者の証拠を伴う完全な対応。
ソースレビューや単体テストだけで 100 を付けない。

- UVI: 複数 worktree のレビューから agent への指示までの貢献。
- FCI: UI・処理・異常系の接続と受入条件。
- CEI: レビューできる比較文脈と対象ファイルの選択能力。
- UEI: 既存の操作フローの中で目的を完了できる度合い。
- FRI: snapshot の整合性、読み取り境界、回帰検証の証拠。

| 指標 | 重み | 改善前 | 改善後・暫定 | 根拠 |
| --- | ---: | ---: | ---: | --- |
| UVI | 25% | 75 | 80 | 実際のマージ先と関係するファイルに基づくレビューを可能にする |
| FCI | 25% | 75 | 70 | 必要経路は接続済みだが、変更した native UI と全体 gate が未検証 |
| CEI | 20% | 50 | 75 | 比較元とファイル条件の明確な制約を解消 |
| UEI | 15% | 50 | 65 | toolbar / palette / filter と通常メニューに統合。操作時間は未測定 |
| FRI | 15% | 75 | 70 | Git / IPC の証拠を得た一方、UI の race 対策は実行検証待ち |
| **FVI** | **100%** | **66.25** | **72.75** | **+6.50 pt、主観評価・暫定** |

FCI / FRI の減点は確認済みの動作劣化を意味しない。既存版の CI 実績と、
今回追加した UI の未検証を区別して評価に残した。

新規のローカル閲覧は改善前を **「未提供」**とする。
実装後の暫定評価は UVI 75 / FCI 70 / CEI 75 / UEI 65 / FRI 75、**FVI 72.25**。
改善前を 0 に置き換えた差分は示さない。

## D. 変更ファイル

| ファイル | 変更・目的 | 検証 |
| --- | --- | --- |
| `widgets/repo-browser/src/git.rs` | ref 解決・候補・SHA 固定・共通比較・エラー・textconv 抑止 | 実 Git 60 テスト |
| `widgets/repo-browser/src/model.rs` | 同じファイルに対する path / status / 除外と既存条件の合成 | 16 テスト |
| `widgets/repo-browser/src/live.rs` | 比較元 command / snapshot、ローカル読取、権限、再接続、復旧 | 実 Git / IPC を使う Cargo harness |
| `widgets/repo-browser/src/live_tests.rs` | 新機能・異常系・再接続の受入テスト | 同上 |
| `widgets/repo-browser/src/ui.rs` | 比較元 toolbar / palette、pending 表示、引用、local 表示、選択復元 | ソースレビュー・format。native 型検査・UI テスト未実行 |
| `widgets/repo-browser/src/main.rs` | `--base` と共通 `--repo` / 既存 `--worktree` の解析 | 実 parser を抽出した 2 テスト。binary 全体は未ビルド |
| `crates/noa-app/src/helper_program.rs` | 通常メニューから cwd を共通契約で引き渡す | helper 19 テスト・登録整合性 |
| `docs/REPO_BROWSER.md` | 日本語の利用手順・入力仕様・制約 | 実装との照合 |
| `docs/FEATURES.md` | 機能一覧と接続条件を更新 | 同上 |
| `docs/feature-map.md` | 実装箇所・検証コマンドの対応 | 同上 |
| 本ファイル | 固定評価基準と結果、未検証、残候補 | ログ・実装との照合 |

## E. 品質保証と未検証

### 固定 14 条件と確認結果

「確認済み」は記載したテスト層で確認できたことを指し、native E2E の代わりにはならない。

| # | 実装前に固定した受入条件 | 判定・証拠 |
| ---: | --- | --- |
| 1 | local / remote / tag を曖昧なく候補に出す | 一部: 実 Git の完全 ref・上限は成功。メニューは未実行 |
| 2 | 明示 ref を安全に解決し、不正・欠落・曖昧名で main に戻らない | 確認済み: Git、CLI 解析 |
| 3 | 一覧・patch・履歴・マージ予測で同じ base commit を使う | 確認済み: ref 移動を含む実 Git / live |
| 4 | HEAD 欠落・共通祖先なしを clean と誤表示しない | 確認済み: Git / local のエラー結果 |
| 5 | base 切替で古い snapshot と引用を無効にする | 未検証: UI 回帰テストを追加済み、実行環境不足 |
| 6 | path / status 条件が同じ file に一致する | 確認済み: model |
| 7 | 否定・Unicode・空値・不正値が決定的に処理される | 確認済み: model |
| 8 | 既存 worktree token の意味を維持する | 確認済み: model、一般語・conflict・merge-conflict の回帰 |
| 9 | 切断中に更新と 3 diff mode が使える | 確認済み: 実 Git / worker loop |
| 10 | ローカルで commit / merge 内容を取得できる | 確認済み: worker loop / 実 Git |
| 11 | pane 操作に live 接続と既存 scope を要求する | 一部: 未接続送信・read-only focus 拒否・scope の復元は成功。全 UI 操作と scope 組合せは未実行 |
| 12 | 再接続時に対象を保持し worktree を重複させない | 確認済み: 実 IPC server / client と fixture backend |
| 13 | index・refs・作業ファイルを変えず external diff / textconv を実行しない | 確認済み: byte / ref 不変と副作用検知の Git テスト |
| 14 | 既存の引用・由来制約・prompt 処理・出力上限を維持する | 一部: prompt / escaping / 出力上限は成功。引用・由来の UI は未実行 |

### PR 作成前のローカル実行結果

- 元の Git / model: **50 成功、0 失敗**。元 commit の実ソースを使った標準ライブラリ harness。
- 変更後の Cargo harness: **133 成功、0 失敗、既存ベンチマーク `bench_refresh` 1 件未実行**。Git 60 / model 16 / live 38 / helper 19。実 `noa-ipc` / `noa-config` と production の Git / model / live / helper module を使用。
- CLI 解析: **2 成功、0 失敗**。production の関数・usage・テストを変更せず抽出した最小 harness。
- 新 UI 回帰テスト: **11 件追加、ローカルでは未実行**。GUI 用依存関係・native 環境を含む全 binary の検証は別途必要。
- registration checker: **不整合 0**。agent hook **6**、skill installer **9**、registration fixture **18** の Python テスト成功。
- workspace / widget の rustfmt、依存境界、`git diff --check`: 成功。
- `scripts/verify.sh --full`: 未通過。Rust 1.92.0 は用意したが、未取得の依存関係、clippy、`appstreamcli`、空き容量が制約。製品側の依存・lockfile・gate は変更していない。
- 改善前 commit の [既存 CI](https://github.com/simota/Noa/actions/runs/46253991833): Linux / macOS core / macOS widgets の 3 job 成功。**変更版の成功とは扱わない。**
- 変更版の GitHub CI は pull request で確認する。ローカル検証の結果と CI の結果は区別する。

Cargo harness に含まれる Git / model の 76 件を、別の成功件数として重複加算しない。
依存 crate 自身の全単体テストを実行したという意味でもない。

### 重要な制約・リスク

- macOS / Linux の native UI、キーボード、アクセシビリティ、狭幅表示、実 Noa の再起動、実 agent CLI の起動は未検証。
- 比較元・フィルタ・指示原稿はウィンドウ内のみ。終了後の保存・復元はない。
- ref 候補は最大 512 件・1 MiB。メニュー外の ref も `--base` で指定できる。
- 共通比較元として意味が変わる `HEAD` / `@` / worktree 私有 ref は使えない。曖昧名は完全 ref で指定する。
- コミットは最新 50 件、差分・preview は 2 MiB。remote tracking ref の自動 fetch はしない。
- `git merge-tree` は従来どおり Git object を作る。index・branch・作業ファイルは変更しない。
- textconv と external diff は無効化するが、Git の全設定を無視する sandbox ではない。既存の clean filter / custom merge driver まで一律に無効化したとは主張しない。
- 走査時間・メモリ・操作時間の性能ベンチマークは未測定。大規模 repository の体感性能を保証する数値はない。

## F. 残す候補と追加しなかった機能

| 候補 | ユーザー価値・必要性 | 今回の判断 |
| --- | --- | --- |
| 原稿・比較条件の保存と復元 | 長いレビューの中断・再開に有用 | 優先候補。引用の provenance、複数 window の整合性、保存先と扱う機密情報を設計し、GUI 検証できる段階で追加 |
| 50 件を超える履歴のページング | 長寿命 branch のレビューに有用 | 履歴取得・選択維持・フィルタ範囲を設計して別段階で検証 |
| stage / commit / merge / reset | 一部の開発作業には有用 | 読取とレビューの責務を越え、破壊的操作の復旧設計が必要。今回の要件達成には不要 |
| Repo Browser 内の独立したタスク管理・AI レビュー engine | 既存 Tasks / Review と役割が重なる | 重複と維持コストが大きく、追加しない |
| GitHub Issue / PR 管理の全面組込み | 外部管理まで一画面に集められる | 今回のコード上の不足からは優先性を裏付けられない。認証・同期・公開操作を増やさない |

機能数を増やし続ける段階ではなく、追加した比較・選別・ローカル閲覧を native UI と既存 CI で検証する段階にある。
変更版の pull request では、既存 CI の結果と未検証の native 操作を確認する。
