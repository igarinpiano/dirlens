# Python 版との意図的な差分（DELTAS）

ゴールデンスナップショット（`snapshots/`）は当初 `dirlens.py` の出力から記録し、
その後 **spec（artifacts/rust-rewrite-spec.md）が命じる改善**に該当する箇所のみ
Rust 版既定動作（`record --bin`）で意図的に更新している。このファイルはその差分の台帳である。

検証の分担:

| モード | 何を保証するか |
|---|---|
| `live --bin`（Rust 側に `DIRLENS_COMPAT=python`） | 移植した互換ロジック（正規表現層・内蔵 gitignore）が dirlens.py と**バイト一致** |
| `verify --bin`（既定動作） | Rust 版の既定動作（AST 層・git 層・精度注記込み）がスナップショットと一致 |
| `tier_check.py` / `ast_check.py` | 改善が「実際に改善である」ことの敵対的検証 |

`verify --python` は以下の差分ぶんだけ失敗する（それが台帳と一致していること自体が検証になる）。

## 差分一覧

### 1. アウトライン: AST 第1段による正規表現偽陽性の解消（spec §2 機能1）
- 対象ケース: `ml_outline` / `ml_api` / `ml_agent` / `ml_agent_json` / `ml_json_O` / `ml_json_A`
- 内容: `export const DEFAULT_KIND = (…)` は関数ではないため、AST 層では
  `func DEFAULT_KIND` を出力しない（正規表現層は `export const X = (` を関数と誤検出する）。
- 環境変数 `DIRLENS_COMPAT=python` または `DIRLENS_AST=off` で正規表現層に固定すれば
  Python 版とバイト一致する。

### 2. `--agent` テキスト末尾の精度注記（spec §2 機能5）
- 対象ケース: `*_agent`
- 内容: 出力末尾に「  解析方式: gitignore=… / outline=… / imports=… / tokens=…」の 1 行を追加。

### 3. `--json` の `schema_version`（spec §8）
- 対象ケース: すべての `--json` 系
- 内容: トップレベル先頭に `"schema_version": 1` を追加。フィールド追加は後方互換、
  改名・削除・型変更時にインクリメントする。

### 4. `--agent --json` の `capabilities` / `analysis` メタブロック（spec §2 機能5）
- 対象ケース: `*_agent_json`
- 内容: トップレベル末尾に `capabilities`（このビルド・環境で使える方式）と
  `analysis`（この実行で実際に使った方式）を追加。

### 5. `--check`（新規機能・spec §2 機能5）
- 対象ケース: `check` / `check_json` / `gi_check`（rust_only）
- 内容: dirlens.py には存在しない能力レポート。縮退があると終了コード 1。

### 6. トークン計数: BPE 2層化（spec §2 機能4 の発展・オーナー指示）
- 対象ケース: `-T` を含むすべて（`*_tokens` / `*_agent*` / `*_json_T` 等）
- 内容: Tier1 = tiktoken-rs（o200k_base・データはバイナリ同梱）による正確値。
  5MB 打ち切り時は Python 版と同じ比例補正で概算に戻る。
  Tier2 = 文字数ヒューリスティック（Python 版と同一式）。
  `DIRLENS_TOKENS=heuristic` または `DIRLENS_COMPAT=python`、
  および `tokens-bpe` feature 無効ビルド（wasm 等）では Tier2 に縮退し
  Python 版とバイト一致する。

### 7. テキスト出力の制御文字サニタイズ（セキュリティ強化・v1.1.1）
- 対象ケース: なし（既存フィクスチャは制御文字を含まないため、全ゴールデン・
  live 89/89 とも影響なし）
- 内容: ファイル名・シンボリックリンク先・TODO スニペット・git コミット件名・
  import パス等の攻撃者が制御しうる文字列に含まれる制御文字（Cc カテゴリ）を
  テキスト出力時に `?` へ置換する（エスケープシーケンス注入・ツリー行偽装の防止）。
  Python 版はサニタイズしないため、**制御文字を含む敵対的な入力に限り**
  出力が dirlens.py と一致しない。セキュリティ目的のため
  `DIRLENS_COMPAT=python` でも**無効化しない**（意図的な例外）。
  JSON は serde のエスケープ、HTML は html_escape で従来から安全。

### 8. `-L` 指定時の解析集計のプロジェクト全体化（v1.2.5）
- 対象ケース: `ml_agent_L2`
- 内容: `-L` で表示深さを絞っても、推定トークン数・拡張子別トークン・TODO 件数/
  サンプル・長大関数の集計は全階層スキャンの値を出す（Python 版は表示された
  分だけを集計しており、`missing_tests_count` 等の事前スキャン系集計と挙動が
  食い違っていた）。ツリー由来の集計（Total の dirs/files・拡張子出現数）は
  「表示されたもの」の集計として従来どおり。`DIRLENS_COMPAT=python` では
  Python 版と同じ表示分のみの集計に縮退する。

### 9. `--json` の `has_test` を判定対象外ファイルで null に（v1.2.5）
- 対象ケース: `ml_json_V` / `ml_agent_json` / `rs_agent_json` / `gi_agent_json`
- 内容: テスト欠落検知の対象外（`.py/.js/.jsx/.ts/.tsx/.go`、enhanced 時の
  `.rs` 以外）のファイルに `has_test: true` を返すと「テスト有り」に見える
  ため、null（判定対象外）を返す。`DIRLENS_COMPAT=python` では常時 bool。

### 10. HTML インライン `<script>` の JS アウトライン（v1.2.5）
- 対象ケース: なし（既存フィクスチャの .html にスクリプトが無いため出力不変。
  単体テスト `analysis::ast::js::tests::html_*` で検証）
- 内容: `.html`/`.htm` の src 属性なし・JS タイプの `<script>` ブロックを
  抽出し、oxc でアウトライン（行番号はファイル全体に合わせてオフセット。
  パース失敗ブロックは正規表現へ縮退）。AST 層のみの対応で、
  `DIRLENS_COMPAT=python` / `DIRLENS_AST=off` では従来どおり null。

### 11. 精度注記・capabilities への追記（v1.2.5）
- 対象ケース: `*_agent` / `*_agent_json` / `check_json`
- 内容: `--agent` 末尾の精度注記に「dir sizes=raw disk (gitignore not applied)」
  と outline 対応言語の「html(embedded js)」を追加。JSON では
  `capabilities.outline.html` と `analysis.dir_sizes` を追加（フィールド追加は
  後方互換・schema_version 据え置き）。

### 12. 位置引数が通常ファイルの場合の単一ファイルレポート（v1.2.5）
- 対象ケース: なし（フィクスチャは全てディレクトリ）
- 内容: `dirlens -O src/main.py` のように位置引数へファイルを渡すと、
  エラーではなく `--stdin` と同じ単一ファイルレポート（トークン・
  アウトライン・TODO）を返す。ドキュメントが以前から謳っていた挙動を
  実装に合わせた（Python 版はエラー）。

### 13. Rust import 解決のクレート境界対応と循環検出の改善（v1.2.7）
- 対象ケース: なし（rust_lang フィクスチャは Cargo.toml がスキャンルートに
  あるため出力不変。単体テスト `analysis::index::tests::{crate_of_nested_cargo,
  mod_key_is_crate_relative, module_map_separates_crates}` で検証）
- 内容: (1) Cargo.toml のあるディレクトリをクレート境界として検出し、
  `crate::`/`self::`/`super::` をクレート単位で解決する（モノレポ/
  ワークスペースのサブクレートに対応。従来はスキャンルート直下の `src/` 前提で、
  サブクレートのファイルを `--focus` すると依存元が過少に出た）。
  (2) `mod x;` 宣言のみのエッジ（use で参照されないもの）を循環依存の検出
  から除外する（lib.rs/mod.rs⇄子モジュールの往復が全て循環として報告される
  ノイズの解消。imports/imported_by/focus のグラフには残る）。
  (3) `--focus` で対象ファイルの上位にネストした tsconfig.json /
  jsconfig.json / package.json / go.mod がある場合、解決が不完全になりうる旨の
  注意書き（JSON では `note` フィールド）を付ける。
  いずれも enhanced 層のみ（`DIRLENS_COMPAT=python` / `DIRLENS_AST=off` では
  従来どおり）。

### 14. git 連携のサブディレクトリ・スキャン対応（v1.2.8）
- 対象ケース: なし（フィクスチャは git リポジトリではないため出力不変。
  単体テスト `analysis::gitlog::tests::{remap_strips_prefix_and_drops_outside,
  remap_noop_at_repo_root}` / `analysis::gitstatus::tests::{scan_relative_prefix,
  since_strips_repo_prefix}` で検証）
- 内容: git の出力パスはリポジトリルート相対だが、ツリー側はスキャンルート
  相対のため、リポジトリのサブディレクトリをスキャンルートに指定すると
  突き合わせがズレていた（Python 版から一貫したバグ）。症状: `-H` で
  コミット注釈がほぼ消え、同名ファイルがルートにあると**誤った履歴が黙って
  付く**・ホットスポットにスキャン対象外のファイルが混入 / `--since` が
  「変更なし」と空を返す / `--api-diff` が現存シンボル全削除（+0/-N）を誤報
  しスキャン対象外のファイルも混入 / `--status` のマークが付かない。
  `GitProvider::repo_prefix()`（`git rev-parse --show-prefix`）を追加し、
  git のパスをスキャンルート相対へ変換・対象外パスは除外するよう修正
  （`git show` へはリポジトリ相対のまま渡す）。`--since`/`--status`/
  `--api-diff` は Rust 版独自機能のため無条件に修正。`-H` のみ
  `DIRLENS_COMPAT=python` で Python 版と同じ変換なしの挙動に縮退する。

### 15. Python 公開 API 判定のスコープ対応（v1.2.9）
- 対象ケース: なし（multi_lang フィクスチャの .py にネスト定義・非公開クラスの
  メソッドが無いため出力不変。単体テスト `analysis::ast::python::tests::
  {local_defs_are_not_public, methods_follow_class_visibility,
  control_blocks_keep_module_scope}` で検証）
- 内容: Python の AST アウトラインで、関数内のローカル def / class とその
  メンバは `public: false`、クラスメソッドは「名前が `_` 始まりでなく、かつ
  属するクラス自身が公開」の場合のみ `public: true` とする（`if`/`try` 等の
  制御ブロック直下はモジュールレベル扱いのまま）。v1.2.8 以前は名前の
  `_` 始まりだけで判定しており、`-A`（公開 API モード）や `--api-diff` に
  関数内のローカル関数まで公開 API として過剰報告されていた。
  AST 層のみの変更で、`DIRLENS_COMPAT=python` / `DIRLENS_AST=off`
  （正規表現層）は従来どおり名前のみで判定する。

### 16. `--json` の情報付加フィールド（v1.2.9）
- 対象ケース: `json_L2` / `edge_json_T`（再記録済み）
- 内容: (1) `-L` の深さ打ち切りで `children` を省略したディレクトリに
  `"truncated": true` を付ける（`item_count` との照合を不要にする）。
  (2) 5MB 打ち切りの比例概算になったファイルのトークン数に
  `"tokens_estimated": true` を付ける（BPE 正確値と概算を区別可能にする）。
  (3) `--stdin` / 単一ファイルレポートの JSON に `errors` 配列を追加し、
  解決できなかった入力（不存在・ディレクトリ）を黙って落とさず
  `{path, error}` で報告する。重複パスは1回だけ処理する。
  (1)(2) は Python 版に無いフィールドのため `DIRLENS_COMPAT=python` では
  出さない（フィールド追加は後方互換・schema_version 据え置き）。
  (3) は Rust 版独自機能のため compat 対象外。

### 17. アウトラインの `parent`（外側シンボル名）と親付き表示（v1.2.10）
- 対象ケース: `ml_outline` / `ml_api` / `ml_agent` / `ml_agent_L2` /
  `ml_agent_json` / `ml_json_O` / `ml_json_A` / `rs_outline` / `rs_api` /
  `rs_agent` / `rs_agent_json`（再記録済み）
- 内容: ネストしたシンボルに直近の外側シンボル名を持たせる
  （クラスメソッド→クラス名、Rust の impl/trait 内 fn→型/トレイト名、
  関数内ローカル定義→関数名。treesitter 言語も直近の外側対象ノード名）。
  JSON では `parent` フィールド（compat では出さない）、テキスト表示・
  `--api-diff`・長大関数一覧では `def AppRunner.run` / `fn Thing::new` の
  親付き名になる。複数 impl の同名メソッド（`fn label` ×2 等）が
  区別できなかった問題の解消。AST 層のみで、正規表現層
  （`DIRLENS_COMPAT=python` / `DIRLENS_AST=off`）は従来どおり親なし。
  単体テスト `analysis::ast::python::tests::parent_is_nearest_enclosing_symbol`。

### 18. スキャンルート自体が gitignore 対象のときの注記（v1.2.10）
- 対象ケース: なし（gitignored フィクスチャのスキャンルートは ignore 対象外）
- 内容: `-G` 有効時にスキャンルート自体が gitignore 対象だと中身が全て
  隠れ「サイズは大きいのに空」という不可解な出力になるため、Tier1
  （`git check-ignore .`）で検出してテキスト末尾に注記、`--agent --json`
  の `errors` に `root_gitignored` を追加する。`DIRLENS_COMPAT=python`
  では出さない。MCP の `tree`/`analyze` には gitignore 除外を外す
  `include_ignored` パラメータを追加（コアの `Args.include_ignored`、
  CLI にフラグは無い＝ -G を付けなければ同じ）。

### 19. `--json` の `symlink` / `outline_method` フィールド（v1.2.11）
- 対象ケース: `json` / `json_J` / `json_L2` / `json_all` / `ml_agent_json` /
  `ml_json_O` / `ml_json_A` / `rs_agent_json` / `gi_agent_json`（再記録済み）
- 内容: (1) シンボリックリンクのファイルノードに
  `"symlink": {"target": …, "broken": bool}` を付ける（テキストの
  「name → target」矢印表示と同じ情報。broken = リンク先が存在しない
  dangling）。JSON だけリンクが普通のファイルに見えて dangling も判別
  できなかった問題の解消。(2) アウトラインを持つファイルに
  `"outline_method": "ast" | "regex"` を付ける（regex = 構文エラー等による
  縮退で取得漏れがありうることを機械可読に。`--stdin`／MCP `outline` の
  ファイルレポートにも付く）。どちらも Python 版に無いフィールドのため
  `DIRLENS_COMPAT=python` では出さない（フィールド追加は後方互換・
  schema_version 据え置き）。

### 20. 非通常ファイルのスキップ・api_diff の untracked・ルート外パス正規化（v1.2.12）
- 対象ケース: なし（フィクスチャに FIFO/untracked/ルート外参照は無い）
- 内容: (1) `StdFs::read_prefix` が通常ファイル以外（FIFO・ソケット・
  デバイス）を開かずに None を返す。FIFO は open(O_RDONLY) が書き手が
  現れるまでブロックするため、`mkfifo x.py` を含むディレクトリで
  全モードが永久ハングしていた（MCP では stdio サーバーごと固まる）。
  None は読めないファイルと同じ経路（tokens 0・outline なし）に乗る。
  Python 版も同様にハングするが「ハングしないこと」は parity 対象に
  しない（プロバイダ層の修正でコアの出力は不変）。単体テスト
  `providers::tests::read_prefix_skips_fifo`。
  (2) `--api-diff` が working tree の untracked ファイルを
  `git status --porcelain` の `??` から補完する（`--since` と対称に）。
  該当ファイルは `path (untracked)`／`path（未追跡）` の注記付きで
  全公開シンボルが追加扱い。untracked ディレクトリ（`dir/` に集約）は
  走査済みツリーで中のファイルへ展開する。Rust 版独自機能のため
  compat 対象外。
  (3) `--stdin`/`--pack`/`--focus` の入力パスがスキャンルート外のとき、
  従来は与えられた文字列をそのまま返していた（`inner/../x` のような
  未正規化表示）が、解決済みの絶対パスを返す。いずれも Rust 版独自
  機能のため compat 対象外。ルート外の読み取り自体は CLI と同じ
  ローカル権限で動くツールとして意図した仕様（MCP `outline` の
  説明文に明記）。

### 21. トークン読み込み上限のメモリ量に応じた動的化・`capabilities.max_file_bytes`（v1.2.17）
- 対象ケース: `check_json` / `gi_agent_json` / `ml_agent_json` / `rs_agent_json`（`capabilities`
  に `max_file_bytes` フィールドが増えた分のみ再記録済み。値自体は本文再掲）
- 内容: 本文読込・BPE正確計数の対象になる1ファイルあたりの上限（`Cfg.text_read_limit`。
  従来は `TEXT_READ_LIMIT`=5MB 固定）を、CLI がホストの物理メモリ量に応じて
  段階的に引き上げるようにした（8GB未満は5MBのまま、16/32/64GB刻みで
  15/30/50/80MB。判定は `dirlens-cli/src/sysmem.rs`）。`DIRLENS_MAX_FILE_BYTES`
  で明示指定も可能（この場合はメモリ量の自動判定より優先）。実際に使われた値は
  `capabilities.max_file_bytes`（新規フィールド）で機械的に確認できる。
  ゴールデン/live 検証はホストのメモリ量に依存させないため
  `tests/golden/run.py` の `build_env()` で `DIRLENS_MAX_FILE_BYTES=5000000`
  を強制している（無ければ実行機のスペック次第でスナップショットがブレる）。
  `DIRLENS_COMPAT=python` では Python 版とのバイト一致検証のため固定5MBの
  ままメモリ量の自動判定を行わない。
  単体テスト `dirlens-cli/src/sysmem.rs::tests::tiers_are_monotonic_and_floor_is_the_old_constant`。
  なお、5MB超の病的な入力（空白の無い巨大な1トークン等）で BPE 計数が
  fancy-regex の内部バックトラック上限を超えて panic していた既知の問題
  （tiktoken-rs の `vendor_tiktoken.rs` が `Err` を `unwrap()` していた）も
  同時に修正し、`analysis::text_metrics::count_tokens` が catch_unwind で
  回収して Tier2 ヒューリスティックへ縮退するようにした（上限引き上げにより
  この経路への到達可能性が上がるため、安全網として不可欠）。単体テスト
  `analysis::text_metrics::bpe_tests::bpe_pathological_input_falls_back_instead_of_crashing`。

### 22. `--check` の「git repo ではない」を degraded から外す・関連メッセージの是正（v1.2.17）
- 対象ケース: `check` / `check_json`（再記録済み）。`ml_agent_json` / `rs_agent_json`
  の `errors[].gitignore_degraded.message` も文言変更のみで再記録済み
- 内容: `--check` は「このビルド・この環境・この対象ディレクトリで dirlens が
  どの解析方式を使えるか」を報告する設計だが、これまで「対象ディレクトリが
  git work tree ではない」ことも `degraded`（終了コード1）に数えていた。これは
  git バイナリ自体が無い等の環境/ビルド側の能力不足とは性質が異なり、単に
  「今回のスキャン対象がたまたま git 初期化されていない」という対象ディレクトリ
  固有の事実（ダウンロードしたコード・データフォルダ等では普通のこと）であり、
  修正できる/すべき欠陥ではない。git 自体が使える場合はこれを degraded から
  除外し、`gitignore (-G):` 行に「git は使えるが対象が git リポジトリではない」
  旨を注記するだけに変更した（git バイナリが本当に無い場合は従来どおり
  `deg_no_git` として degraded のまま）。`--agent --json` の
  `errors[].gitignore_degraded` メッセージも同様に、"git check-ignore
  unavailable" という（git が使えるのに「unavailable」と言い切る）誤解を招く
  文言から、状況に応じた正確な文言（git 自体は利用可能/本当に未インストール）
  に分けた。いずれも Rust 版独自機能のため `DIRLENS_COMPAT=python` は影響を
  受けない（元々 compat では `--check`/`errors` 自体を出さない）。

### 23. `--mcp` 経路が DIRLENS_* 環境変数・永続キャッシュを無視していた不整合の修正（v1.2.17）
- 対象ケース: なし（golden/live は `--mcp` を経由しないため無関係。
  `dirlens-cli/src/mcp.rs::tests::analyze_tool_annotates_tree_with_heavy_extras` で
  MCP 経路の回帰を検証）
- 内容: `main()` は `--mcp` フラグを見た時点で `mcp::serve()` へ即 return して
  おり、その後段にある DIRLENS_GITIGNORE / DIRLENS_AST / DIRLENS_TOKENS /
  DIRLENS_MAX_WORKERS / DIRLENS_MAX_FILE_BYTES / DIRLENS_COMPAT の反映と
  永続トークンキャッシュのセットアップを一切通らないまま `mcp.rs::run_tool` が
  `dirlens_core::run()` を直接呼んでいた。同じバイナリ・同じプロセス環境で
  動くにもかかわらず、これらの環境変数（特に本PRで追加した
  DIRLENS_MAX_FILE_BYTES）や永続キャッシュが CLI 経由の呼び出しにしか効かず
  MCP 経由では常に素の既定値（DIRLENS_MAX_FILE_BYTES なら固定5MB、キャッシュ
  なら毎回フルコスト）になっていた。環境変数の反映ロジックを
  `dirlens-cli/src/envcfg.rs` へ切り出して `main()` と `mcp.rs::run_tool`
  （新設した `run_dirlens` 経由）の両方から呼ぶようにし、永続キャッシュも
  MCP 経路で有効化した。この切り出しの際に `Args::merge_aliases()`
  （`--agent` 等のフラグ束展開）の呼び出しを一度失念し、`analyze` 等の
  MCP ツールが `capabilities` は返すのにツリー本体の `tokens`/`outline`/`git`
  等の注釈が一切付かなくなる回帰を作り込んだが、上記の回帰テストで検出・修正
  済み。

### 24. `--clear-cache`（新規機能・v1.2.17）
- 対象ケース: なし（永続キャッシュの管理機能で、ツリー/JSON出力は不変。
  単体テスト `dirlens-cli/src/cache.rs::tests::{clear_dir_removes_only_token_cache_files,
  clear_dir_missing_directory_is_zero_not_error}`）
- 内容: 永続トークンキャッシュ（`~/.cache/dirlens/tokens-*.json`）を手動で
  全削除して終了するフラグ。dirlens.py に無い Rust 版独自機能。

### 25. `--compare` の比較先 `.gitignore`・バイナリ拡張子の内容判定ほか（v1.2.23）
- 対象ケース: なし（golden に `--compare` ケースは無く、バイナリ拡張子の
  フィクスチャ `big.bin` / `image.png` は先頭に NUL を含むため判定が変わらない。
  回帰テスト `dirlens-cli/tests/cli_regressions.rs`）
- 内容:
  - `--compare DIR -G`: 比較先 B 側にも B 自身のルート `.gitignore` を適用する。
    dirlens.py（と v1.2.22 以前の Rust 版）は A の無視パターンを B の走査に
    使い回すため、B 直下の `.gitignore` が一切読まれず、B 側で無視されるべき
    ファイルが「Only in the second tree」に混入した。**`DIRLENS_COMPAT=python`
    でも修正後の挙動**（Python 版の不具合を再現する意味が無いため）。
  - バイナリ拡張子（`.png` 等）のファイルも先頭 8KB を嗅ぎ、NUL を含まない妥当な
    UTF-8 ならテキストとしてトークン・TODO・アウトラインを取る（Python 版は拡張子
    のみで判定）。`DIRLENS_COMPAT=python` では従来どおり拡張子のみ。
  - `--ai` / `-C` + `--budget` のクリップボードに `(fitted to --budget …)` 注記を
    残す（v1.2.21〜v1.2.22 は除去していた。stdout と同一内容に戻した）。

### 26. 全体監査で見つかった不具合の修正（v1.2.23 以降・未リリース）
- 対象ケース: なし（golden の既存ケースは不変。`run.py live` は全件一致。
  回帰テスト `dirlens-cli/tests/cli_regressions.rs` の
  `follow_symlinks_cycle_terminates_in_every_mode` /
  `dupes_ignores_symlink_aliases` / `budget_with_markdown_keeps_root_line`、
  単体テスト `gitlog::tests::quoted_paths_are_unquoted`、
  `index::tests::ts_esm_js_specifier_maps_to_ts_source`、
  `cache::tests::flush_prunes_superseded_versions_of_the_same_file`）
- 内容（特記の無いものは `DIRLENS_COMPAT=python` でも修正後の挙動。Python 版の
  ハング・誤表示を再現する意味が無いため）:
  - `-l` で自己参照シンボリックリンクがあると `--csv` / `--top` / `--dupes` /
    `--compare` / `--api-diff` が無限に再帰していた。
    木表示と同じ「祖先の実パス集合」による循環検出をフラットな走査にも入れた。
  - `-l` の `--json` / `--html`（リッチ版）でリンク先ディレクトリが「ファイル」と
    して出ていた。ディレクトリとして展開し、JSON には
    `"symlink": {"target", "broken": false}`、循環時は `"cyclic": true` と空の
    `children` を付ける。HTML は循環リンクを葉として表示。互換モードでは従来どおり。
  - JSON のディレクトリ `path` は互換モード以外で常に `/` 区切り（Windows で
    ファイルは `/`・ディレクトリは `\` と混在していた）。
  - `-H`: 非 ASCII・空白・引用符を含むファイル名が `git log` で C 形式に
    クォートされ、コミット情報が付かなかった（`core.quotePath=false` で起動し、
    残るクォートも解除する）。
  - `--since REF`: REF が同名のファイルと衝突すると pathspec と解釈されていた
    （`git diff ... REF --` で区切る）。
  - `--status` と `--since` 併用時、status に無いファイルは `--since` の状態文字を
    印として出す（以前は印が無く、なぜ表示されているか分からなかった）。
  - `--dupes`: 同じ実体を指すシンボリックリンク等を重複として数えない。グループと
    パスの並びを決定的にし、英語の件数表記を `1 group` / `N groups` にした。
  - `--api-diff`: フィルタで木から外れたファイルの全シンボルを「削除」と誤報告
    していた件、`git rm --cached` で索引から外れたが作業ツリーに残るファイルを
    削除と変更の両方に出していた件、追跡外ファイルの二重計上を修正。
  - `--budget`: `-m` / `--ai` で先頭の "```" フェンスだけ残してルート行を削って
    いた件、カラー出力時に ANSI エスケープまでトークンとして数えていた件を修正。
  - `--pack` の切り詰め注記が実際の読み込み上限に関係なく "5MB" 固定だった。
  - `--csv` / `--mermaid` / `--dot` / `--top` / `--dupes` / `--compare` / `--pack`
    の見出し・TUI でもファイル名の制御文字をサニタイズ（7 と同じ扱い）。CSV は
    `,` / `"` を含むときだけクォートする。DOT のラベルは `\` と `"` をエスケープ。
  - プリセット内の `--lang` が無視されていた。
  - TUI が `DIRLENS_*` 環境変数を反映していなかった。
  - MCP サーバーがツール実行中の panic でプロセスごと落ちていた（エラー応答で返す）。
  - 永続トークンキャッシュが同一ファイルの古い版のエントリを捨てず、際限なく
    肥大化していた（書き出し時に今回更新したファイルの旧エントリを削除）。
  - Tier1 gitignore の事前走査が `.git/` と（`-a` 無しでは表示されない）隠し
    ディレクトリまで降りていた（出力は不変・速度のみ）。
  - JS/TS の相対 import: TypeScript ESM の書き方 `./foo.js` → `foo.ts`/`foo.tsx`、
    `.jsx` → `.tsx`、`.mjs` → `.mts`、`.cjs` → `.cts` を、実在する `.js` が無い場合
    に読み替えて解決する。**互換モードでは従来どおり**（dirlens.py と同じ候補のみ）。

## 差分に該当しないもの（バイト一致を維持）

- tree 互換フラグ全般・テキスト/JSON/HTML の構造・サマリ行
- gitignore は両層が一致するパターンではバイト一致（差分が出るパターンは
  `tier_check.py` が仕様どおりであることを検証）
- 上記 1〜6 はすべて `DIRLENS_COMPAT=python` で無効化でき、その状態では
  全出力が dirlens.py とバイト一致する（live モードが常時検証。
  例外は 7 のサニタイズのみ＝制御文字を含む入力に限る）
