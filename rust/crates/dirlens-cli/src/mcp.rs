//! MCP（Model Context Protocol）サーバーモード（--mcp）。
//!
//! stdio 上の改行区切り JSON-RPC 2.0。エージェントホスト（Claude Code / Cursor 等）に
//! dirlens の解析をネイティブツールとして公開する。外部依存なしの手書き実装
//! （必要なのは initialize / tools/list / tools/call / ping のみ）。
//!
//! 登録例（Claude Code）: `claude mcp add dirlens -s user -- dirlens --mcp`
//! （-s user を付けないと local scope になり、登録時のカレントディレクトリの
//! プロジェクトにしか紐づかない。dirlensは汎用ツールなのでuser scopeが前提）

use std::io::{BufRead, Write};

use serde_json::{json, Map, Value};

use dirlens_core::provider::NoClipboard;
use dirlens_core::{execute, prepare, Args, RunResult, Session};

use crate::providers::{StdFs, StdGit};

const PROTOCOL_VERSION: &str = "2024-11-05";

fn tool_defs() -> Value {
    let obj = |props: Value, required: Vec<&str>| {
        json!({"type": "object", "properties": props, "required": required})
    };
    let path_prop = json!({"type": "string", "description": "target directory (default: current directory)"});
    let include_ignored_prop = json!({"type": "boolean", "description": "set true to include gitignored entries (node_modules/, target/, ...) in the listing. Useful when the target directory is itself gitignored — the default gitignore filter would then hide ALL of its contents and return an empty tree (a note in the output says so when this happens)"});
    let depth_prop = json!({"type": "integer", "description": "how many directory levels deep to show (default: unlimited, i.e. the full tree). Project-wide counts and summaries (TODO count, hotspots, etc.) always cover the whole project regardless of this value — only the tree/listing gets shallower. If you don't know how big the project is yet, don't omit this on the first call: pass a small value like 1 or 2, or use `estimate`/`budget` where available instead of guessing"});
    let unlimited_depth_prop = json!({"type": "boolean", "description": "set true to force the full, unlimited-depth tree even though this tool normally defaults `depth` to a small number when it's omitted. Ignored if `depth` is also set (an explicit `depth` always wins)"});
    json!([
        {
            "name": "analyze",
            "description": "Full project analysis (tree + tokens + git + TODOs + missing tests + entry points + outline + import graph + config files) as JSON. Equivalent to `dirlens --agent --json`. Good first call to understand an unfamiliar project — but treat it as a tool to come back to, not a one-shot bootstrap: your picture of the tree/dependency graph/TODOs goes stale as you and the project change, so call it again (or use the cheaper `since`/`focus`/`todos` for a lighter mid-session refresh) whenever you're about to act on information you haven't rechecked recently, not only at the very start. Guidance for an early call on a project you know nothing about: call with `estimate: true` (returns a few lines, negligible cost) to see the token cost per depth level, THEN decide — either set `depth` to a small number (1-2) for a quick look, or set `budget` to a token ceiling and let it auto-fit. Calling this with no `depth`/`budget`/`estimate` on a large project can return tens of thousands of tokens and get rejected or truncated by the host: most MCP hosts cap a single tool response (Claude Code's default cap is 25000 tokens), so if the estimate for the level you want exceeds your host's cap, use `budget` below the cap (e.g. 20000) instead of running uncapped. Note: if `path` points to a FILE instead of a directory, the response is a single-file report ({files: [{path, tokens, outline, todos, ...}]}, the same shape as `outline` with `files`) rather than the project analysis, and `depth` is ignored.",
            "inputSchema": obj(json!({
                "path": path_prop,
                "depth": depth_prop,
                "budget": {"type": "integer", "description": "cap the response to about this many tokens (o200k BPE) by auto-trimming depth, then annotations, then tree rows. When set, returns compact annotated TEXT instead of JSON — use this instead of guessing a `depth`"},
                "include_ignored": include_ignored_prop.clone(),
                "estimate": {"type": "boolean", "description": "instead of running the analysis, return a few-line table of token cost per depth level (-L 1, -L 2, -L 3, full). Use this FIRST on any project whose size you don't know, to pick a sensible `depth` or `budget`. Levels that exceed the host's tool-response cap (MAX_MCP_OUTPUT_TOKENS if set, else Claude Code's default 25000) are marked with ⚠ in the table — those will fail if run uncapped, so use `budget` below the cap instead. The table also shows the full tree measured as budget-style TEXT, which is usually several times cheaper than the JSON — if that row fits your cap, prefer `budget` over shrinking `depth`. Overrides `budget` if both are set"}
            }), vec![])
        },
        {
            "name": "tree",
            "description": "Plain directory tree with sizes (gitignore applied), as text. On a large or unfamiliar project, pass `depth` (e.g. 1-2) or `budget` on the first call to avoid a very long response — or use `top` if you only want the biggest files/directories rather than the project shape.",
            "inputSchema": obj(json!({
                "path": path_prop,
                "depth": depth_prop,
                "budget": {"type": "integer", "description": "cap the response to about this many tokens (o200k BPE) by auto-trimming depth, then tree rows"},
                "include_ignored": include_ignored_prop.clone(),
                "top": {"type": "integer", "description": "return a flat list of the N largest files and directories instead of a tree — cheap and safe on any project size, no depth guessing needed. Caveat: directory sizes are raw disk usage (du-like), so gitignored contents (node_modules/, target/, ...) still count toward them even though they are excluded from the listing itself"}
            }), vec![])
        },
        {
            "name": "outline",
            "description": "Function/class outline, token count, and TODOs for specific files (AST-based; Python/JS/TS/Rust/Go/C/Java/Ruby/PHP/C#/Kotlin/Swift), as JSON. Accepts multiple files at once — prefer this over calling it once per file. Not just for initial exploration: reach for it right before editing any file (to confirm its current shape) and again afterward (to sanity-check what changed), throughout a session. Every requested path is accounted for: unreadable ones (missing file, directory) are reported in the `errors` array instead of being silently dropped, and duplicate paths are processed once. Nested symbols carry a `parent` field (the class of a method, the impl type of a Rust fn, the enclosing function of a local def), so two same-named methods from different classes/impls are distinguishable. Each file also reports `outline_method`: \"ast\" (language parser) or \"regex\" (degraded — e.g. the file has syntax errors — so symbols may be missing). If `files` is omitted, it instead walks the whole project and returns its public API (public symbols only, like `dirlens -A`); in that mode `depth` defaults to 2 to keep the response small (directories cut off by `depth` carry `truncated: true`). Pass a larger `depth`, or `unlimited_depth: true` for no limit at all (may be a very large response on a big project), or pass `files` explicitly once you know which ones you need.",
            "inputSchema": obj(json!({
                "files": {"type": "array", "items": {"type": "string"}, "description": "file paths to analyze (resolved against `path` when relative). Files outside `path` are allowed (this runs with local user permissions, same as the CLI) and come back with a normalized absolute path instead of a relative one. Omit for a project-wide public API outline. An empty array returns an empty result — it does NOT trigger the project-wide mode; only omitting the key does"},
                "path": path_prop,
                "depth": depth_prop,
                "unlimited_depth": unlimited_depth_prop
            }), vec![])
        },
        {
            "name": "imports",
            "description": "Local import/dependency graph: most-depended-on files, circular dependencies, and a flat JSON list of files that actually import something or are imported (files with no import relationships at all are omitted, unlike `analyze`/`tree` annotations — cheap on any project size, no `depth`/`budget` needed). Set `format` to get a Mermaid or Graphviz DOT diagram of the whole graph instead (unfiltered, since diagrams need the full graph).",
            "inputSchema": obj(json!({
                "path": path_prop,
                "format": {"type": "string", "enum": ["json", "mermaid", "dot"], "description": "output format (default: json, flat and filtered as described above). mermaid/dot return the full unfiltered graph as a diagram"},
                "limit": {"type": "integer", "description": "cap the number of files in the flat JSON list (default: unlimited). The response always carries `total_files` and `truncated` so a cut list is detectable; note `imported_by`/`most_depended_on` may name files that fell outside the returned list. Ignored for mermaid/dot format"}
            }), vec![])
        },
        {
            "name": "focus",
            "description": "Impact analysis for one file: what it imports and what imports it (direct + transitive), as JSON. Use before refactoring to see the blast radius, and again afterward — or before any later work that touches the same area — to keep that picture current; it's cheap enough to call repeatedly through a session rather than once per task. Nested Rust crates (Cargo.toml in a subdirectory) are resolved automatically, so calling from the repo root is fine for Rust. For JS/TS/Go files inside a nested sub-project (its own tsconfig.json/package.json/go.mod), alias resolution is rooted at `path` — the result carries a `note` field when this might make it incomplete; in that case re-run with `path` set to that subdirectory.",
            "inputSchema": obj(json!({"path": path_prop, "file": {"type": "string", "description": "project-relative source file"}}), vec!["file"])
        },
        {
            "name": "todos",
            "description": "TODO/FIXME/HACK/XXX comments across the project, as a flat JSON list of {path, line, kind, text} — only files that actually have one are included (files with none are omitted, unlike `analyze`/`tree` annotations — cheap on any project size, no `depth`/`budget` needed). Cheap enough to re-check periodically over a long session, not just once, since edits (yours or others') keep adding and resolving TODOs.",
            "inputSchema": obj(json!({
                "path": path_prop,
                "limit": {"type": "integer", "description": "cap the number of TODO items returned (default: unlimited). The response carries `truncated: true` when the list was cut; `todo_count` is always the project-wide total"}
            }), vec![])
        },
        {
            "name": "since",
            "description": "Only the files changed since a git ref (default HEAD), as a JSON tree annotated with tokens, outline, and TODOs per changed file. Much cheaper than re-running analyze, so use this liberally throughout a session — after every meaningful edit or batch of edits, not only when something feels stale — to keep your picture of the project current as you work.",
            "inputSchema": obj(json!({
                "path": path_prop,
                "ref": {"type": "string", "description": "git ref to diff against (default: HEAD, i.e. uncommitted changes)"}
            }), vec![])
        },
        {
            "name": "history",
            "description": "Recent git activity as compact text: tree annotated with each file's last commit, plus frequently-changed hotspot files. `depth` defaults to 1 here (unlike other tools) to stay small automatically — the hotspot list itself always covers the whole project regardless, so you rarely need to raise it. Pass `depth` explicitly, or `unlimited_depth: true`, to see every file's last-commit line instead of just the top level.",
            "inputSchema": obj(json!({"path": path_prop, "depth": depth_prop, "unlimited_depth": unlimited_depth_prop}), vec![])
        },
        {
            "name": "api_diff",
            "description": "Public API diff against a git ref (added/removed public symbols) to spot breaking changes, as text. Untracked files are included too (their public symbols show as added, with an \"(untracked)\" mark on the file), so new files count even before `git add`.",
            "inputSchema": obj(json!({
                "path": path_prop,
                "ref": {"type": "string", "description": "git ref to compare the public API against (e.g. a release tag or HEAD~5)"}
            }), vec!["ref"])
        }
    ])
}

/// `dirlens_core::run` 相当だが、CLI（main.rs）と同じ DIRLENS_* 環境変数の反映
/// （envcfg::apply）と永続トークンキャッシュを間に挟む。`dirlens_core::run` を
/// 素通しで使うと、CLI 経由なら効くはずの DIRLENS_MAX_FILE_BYTES /
/// DIRLENS_MAX_WORKERS / DIRLENS_GITIGNORE / DIRLENS_AST / DIRLENS_TOKENS /
/// DIRLENS_COMPAT や永続キャッシュが MCP 経由の呼び出しにだけ効かなくなる
/// （同じバイナリ・同じプロセス環境なのに経路で挙動が食い違うのは意図しない差）。
fn run_dirlens(mut a: Args) -> RunResult {
    // -G/--tokens/--outline 等のフラグ束展開（--agent 等のエイリアス）。
    // dirlens_core::run が内部で必ず呼んでいるのと同じ手順（prepare 単体では
    // 呼ばれない）。忘れると --agent 相当のフラグが tokens/outline/git 等へ
    // 展開されず、capabilities は出るのにツリー本体に注釈が一切付かなくなる。
    a.merge_aliases();
    let mut cfg = match prepare(&a, &StdFs, false) {
        Ok(cfg) => cfg,
        Err(res) => return res,
    };
    let env_cfg = crate::envcfg::apply(&mut cfg);
    let mut sess = Session::new(&StdFs);
    let cache_enabled = crate::envcfg::cache_env_enabled(env_cfg.compat_python);
    let file_cache = crate::cache::StdCache::new(&cfg.root);
    if cache_enabled {
        sess.cache = Some(&file_cache);
    }
    let res = execute(&mut sess, &mut cfg, &StdGit, &NoClipboard);
    if cache_enabled {
        file_cache.flush();
    }
    res
}

/// estimate が失敗したときに添えるホスト応答上限の注記（見積もり表の文言と揃える）。
fn estimate_cap_note(cap: i64) -> String {
    format!(
        "note: host response cap is ~{} tokens — when retrying, pass a budget below the cap (e.g. {}).\n",
        cap,
        (cap - 5000).max(cap * 4 / 5)
    )
}

/// ツール実行。成功時は (テキスト, is_error=false)。
fn run_tool(name: &str, args_val: &Map<String, Value>) -> (String, bool) {
    let path = args_val
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or(".")
        .to_string();
    let depth = args_val.get("depth").and_then(|v| v.as_i64());
    // 負の depth は「ヘッダは全体・本体は空」という矛盾した出力になるため拒否する
    // （0 は「サマリのみ」の正当な使い方なので許可）
    if let Some(d) = depth.filter(|d| *d < 0) {
        return (
            format!("error: depth must be >= 0, got {} (use 0 for a summary-only view)", d),
            true,
        );
    }
    let include_ignored = args_val
        .get("include_ignored")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    // depth 未指定時に既定値を入れるツール（outline の -A 相当 / history）向けの
    // オプトアウト。true なら既定値を入れず None（無制限）のままにする
    let unlimited_depth = args_val
        .get("unlimited_depth")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    // todos / imports のフラット出力用（該当なしファイルの空配列を除いた後の件数上限）
    let limit = args_val
        .get("limit")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);

    let mut a = Args {
        path,
        depth,
        lang: Some("en".to_string()),
        ..Default::default()
    };
    match name {
        "analyze" => {
            a.agent = true;
            a.include_ignored = include_ignored;
            // --budget はコアがテキスト経路でのみ処理するため、指定時は JSON では
            // なく予算調整済みテキストを返す
            if args_val
                .get("estimate")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                a.estimate = true;
                // 見積もり表にホスト応答上限との比較を出す。上限はホストが
                // サーバー環境に伝える MAX_MCP_OUTPUT_TOKENS があればその値、
                // 無ければ Claude Code の既定 25000 を仮定する
                a.estimate_cap = Some(
                    std::env::var("MAX_MCP_OUTPUT_TOKENS")
                        .ok()
                        .and_then(|v| v.trim().parse::<i64>().ok())
                        .filter(|v| *v > 0)
                        .unwrap_or(25_000),
                );
                // analyze の既定出力は JSON（このブロックの else 節）なので、
                // 見積もりも JSON 経路の実サイズで測る。ここを立てないと
                // テキスト経路で測ってしまい、JSON は装飾が多い分実際より
                // 大幅に軽く出て --budget の判断材料として役に立たない
                a.json = true;
            } else if let Some(b) = args_val.get("budget").and_then(|v| v.as_i64()) {
                a.budget = Some(b);
            } else {
                a.json = true;
            }
        }
        "tree" => {
            a.gitignore = true;
            a.include_ignored = include_ignored;
            a.budget = args_val.get("budget").and_then(|v| v.as_i64());
            if let Some(n) = args_val.get("top").and_then(|v| v.as_u64()) {
                a.top = Some(n as usize);
            }
        }
        "outline" => {
            let files_arg = args_val.get("files").and_then(|v| v.as_array());
            // `files: []`（キーはあるが空）は「0ファイルのアウトライン」= 空の
            // 結果を返す。プロジェクト全体の公開 API はキー自体の省略でのみ
            // 発動する（空配列で意図せず全体スキャンが走るのを防ぐ）
            if files_arg.map(|arr| arr.is_empty()).unwrap_or(false) {
                let empty = json!({
                    "schema_version": dirlens_core::render_json::SCHEMA_VERSION,
                    "files": [],
                    "errors": [],
                });
                let mut s = serde_json::to_string_pretty(&empty).unwrap_or_default();
                s.push('\n');
                return (s, false);
            }
            let files: Vec<String> = files_arg
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            if files.is_empty() {
                // files 省略時はプロジェクト全体の公開API（-A 相当）。
                // -A は全ツリーを歩く方式で depth 未指定だと肥大化しうるため
                // （実測: このリポジトリで 145,016 文字・MCP応答上限超過）、
                // 呼び出し側が depth を指定しなければ 2 を既定にして安全側に倒す
                a.api = true;
                a.gitignore = true;
                a.json = true;
                if a.depth.is_none() && !unlimited_depth {
                    a.depth = Some(2);
                }
            } else {
                // 相対パスは path 基準に解決する（サーバーの cwd はホスト依存のため）
                let base = std::path::Path::new(&a.path);
                let files = files
                    .into_iter()
                    .map(|f| {
                        if a.path != "." && std::path::Path::new(&f).is_relative() {
                            base.join(&f).to_string_lossy().into_owned()
                        } else {
                            f
                        }
                    })
                    .collect();
                a.stdin_files = Some(files);
                a.json = true;
                a.git = true;
            }
        }
        "imports" => {
            a.imports = true;
            a.gitignore = true;
            match args_val.get("format").and_then(|v| v.as_str()) {
                None | Some("json") => a.json = true,
                Some("mermaid") => a.mermaid = true,
                Some("dot") => a.dot = true,
                Some(other) => {
                    return (
                        format!("error: unknown format '{}' (expected json, mermaid, or dot)", other),
                        true,
                    )
                }
            }
        }
        "focus" => {
            let Some(file) = args_val.get("file").and_then(|v| v.as_str()) else {
                return ("error: 'file' is required".to_string(), true);
            };
            a.focus = Some(file.to_string());
            a.gitignore = true;
            a.json = true;
        }
        "todos" => {
            a.todo = true;
            a.gitignore = true;
            a.json = true;
        }
        "since" => {
            let git_ref = args_val
                .get("ref")
                .and_then(|v| v.as_str())
                .unwrap_or("HEAD");
            a.since = Some(git_ref.to_string());
            a.gitignore = true;
            a.json = true;
            // 変更ファイルにはトークン・アウトライン・TODO を注釈する
            // （`git diff --name-only | dirlens --stdin --json` と同じ粒度）
            a.tokens = true;
            a.outline = true;
            a.todo = true;
        }
        "history" => {
            a.git = true;
            a.gitignore = true;
            // ファイル毎の git 注釈で JSON は肥大化するためテキスト固定。
            // 深さも既定 1 に抑える（ホットスポット一覧は深さに依らず全体を反映）。
            // unlimited_depth:true が明示されれば無制限（None）のまま通す
            if a.depth.is_none() && !unlimited_depth {
                a.depth = Some(1);
            }
        }
        "api_diff" => {
            let Some(git_ref) = args_val.get("ref").and_then(|v| v.as_str()) else {
                return ("error: 'ref' is required".to_string(), true);
            };
            a.api_diff = Some(git_ref.to_string());
            a.gitignore = true;
        }
        _ => return (format!("error: unknown tool '{}'", name), true),
    }

    // todos は常に、imports は json フォーマット時のみフラット化する
    // （mermaid/dot は図として全体のグラフが要るので素通し）
    let flatten = match name {
        "todos" => true,
        "imports" => a.json,
        _ => false,
    };

    let estimate_cap = a.estimate_cap;
    let res = run_dirlens(a);
    if res.exit_code != 0 {
        let mut msg = if res.stderr.is_empty() { res.stdout } else { res.stderr };
        // estimate 要求が見積もり表に届く前（パス解決・引数検証）で失敗した場合も、
        // ホスト応答上限は伝える。表が出ないと上限を知らないまま無制限で再試行し、
        // 応答上限超過で失敗し続けるため
        if let Some(cap) = estimate_cap {
            if !msg.ends_with('\n') {
                msg.push('\n');
            }
            msg.push_str(&estimate_cap_note(cap));
        }
        (msg, true)
    } else if flatten {
        match serde_json::from_str::<Value>(&res.stdout) {
            Ok(root) => {
                let flat = if name == "todos" {
                    flatten_todos_json(&root, limit)
                } else {
                    flatten_imports_json(&root, limit)
                };
                let mut s = serde_json::to_string_pretty(&flat).unwrap_or(res.stdout);
                s.push('\n');
                (s, false)
            }
            // 予期しない解析失敗時は元の出力をそのまま返す（フォールバック）
            Err(_) => (res.stdout, false),
        }
    } else {
        (res.stdout, false)
    }
}

/// build_json_tree が出す再帰ツリーから "type": "file" のノードだけを集める。
fn walk_files<'a>(node: &'a Value, out: &mut Vec<&'a Map<String, Value>>) {
    let Some(obj) = node.as_object() else { return };
    if obj.get("type").and_then(|v| v.as_str()) == Some("file") {
        out.push(obj);
        return;
    }
    if let Some(children) = obj.get("children").and_then(|v| v.as_array()) {
        for c in children {
            walk_files(c, out);
        }
    }
}

/// `todos` ツール向け: 全ツリーの `"todos": []` 注釈を、該当ファイルだけの
/// フラットな配列に潰す（TODO が無いファイル分の空配列を送らない）。
fn flatten_todos_json(root: &Value, limit: Option<usize>) -> Value {
    let mut files = Vec::new();
    walk_files(root, &mut files);

    let mut items: Vec<Value> = Vec::new();
    for f in files {
        let Some(todos) = f.get("todos").and_then(|v| v.as_array()) else {
            continue;
        };
        let path = f.get("path").cloned().unwrap_or_else(|| json!(""));
        for t in todos {
            let mut m = Map::new();
            m.insert("path".into(), path.clone());
            if let Some(tobj) = t.as_object() {
                for (k, v) in tobj {
                    m.insert(k.clone(), v.clone());
                }
            }
            items.push(Value::Object(m));
        }
    }
    let total = items.len();
    if let Some(n) = limit {
        items.truncate(n);
    }
    let truncated = items.len() < total;

    let todo_count = root
        .get("project_summary")
        .and_then(|p| p.get("todo_count"))
        .cloned()
        .unwrap_or_else(|| json!(total));
    let errors = root.get("errors").cloned().unwrap_or_else(|| json!([]));

    let mut out = Map::new();
    out.insert(
        "schema_version".into(),
        root.get("schema_version").cloned().unwrap_or(json!(1)),
    );
    out.insert("todo_count".into(), todo_count);
    // limit で切り詰めた場合に「全件ではない」ことが応答単体で分かるように
    out.insert("truncated".into(), json!(truncated));
    out.insert("todos".into(), Value::Array(items));
    out.insert("errors".into(), errors);
    Value::Object(out)
}

/// `imports` ツール向け（json フォーマット時）: 全ツリーの
/// `imports`/`imported_by`/`external_imports` 注釈を、いずれか非空のファイルだけの
/// フラットな配列に潰す（import 関係が一切無いファイル分の空配列を送らない）。
fn flatten_imports_json(root: &Value, limit: Option<usize>) -> Value {
    let mut files = Vec::new();
    walk_files(root, &mut files);

    let has_content =
        |v: Option<&Value>| v.and_then(|x| x.as_array()).map(|a| !a.is_empty()).unwrap_or(false);

    let mut items: Vec<Value> = Vec::new();
    for f in files {
        let imports = f.get("imports");
        let imported_by = f.get("imported_by");
        let external = f.get("external_imports");
        if has_content(imports) || has_content(imported_by) || has_content(external) {
            let mut m = Map::new();
            m.insert("path".into(), f.get("path").cloned().unwrap_or_else(|| json!("")));
            m.insert("imports".into(), imports.cloned().unwrap_or_else(|| json!([])));
            m.insert(
                "imported_by".into(),
                imported_by.cloned().unwrap_or_else(|| json!([])),
            );
            m.insert(
                "external_imports".into(),
                external.cloned().unwrap_or_else(|| json!([])),
            );
            items.push(Value::Object(m));
        }
    }
    let total = items.len();
    if let Some(n) = limit {
        items.truncate(n);
    }
    let truncated = items.len() < total;

    let summary = root.get("project_summary");
    let most_depended = summary
        .and_then(|s| s.get("most_depended_on"))
        .cloned()
        .unwrap_or(Value::Null);
    let cycles = summary
        .and_then(|s| s.get("circular_dependencies"))
        .cloned()
        .unwrap_or(Value::Null);
    let errors = root.get("errors").cloned().unwrap_or_else(|| json!([]));

    let mut out = Map::new();
    out.insert(
        "schema_version".into(),
        root.get("schema_version").cloned().unwrap_or(json!(1)),
    );
    out.insert("most_depended_on".into(), most_depended);
    out.insert("circular_dependencies".into(), cycles);
    // limit で切り詰めた場合に「全 N 件中いくつか」が応答単体で分かるように
    // （imported_by には files 一覧に載らないファイル名も現れうる）
    out.insert("total_files".into(), json!(total));
    out.insert("truncated".into(), json!(truncated));
    out.insert("files".into(), Value::Array(items));
    out.insert("errors".into(), errors);
    Value::Object(out)
}

fn respond(out: &mut impl Write, id: Value, result: Value) {
    let msg = json!({"jsonrpc": "2.0", "id": id, "result": result});
    let _ = writeln!(out, "{}", msg);
    let _ = out.flush();
}

fn respond_err(out: &mut impl Write, id: Value, code: i64, message: &str) {
    let msg = json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}});
    let _ = writeln!(out, "{}", msg);
    let _ = out.flush();
}

/// --mcp-setup: 各 MCP ホスト向けの設定手順を、実行中バイナリの絶対パスを
/// 埋め込んで表示する。GUI ホストはシェル PATH を継がないことが多いため、
/// "command" には常に絶対パスを使う。
pub fn print_setup(host: &str, ja: bool) {
    let tr = |en: &'static str, ja_s: &'static str| if ja { ja_s } else { en };
    // npm ラッパー経由でも current_exe はネイティブバイナリ本体を指す
    let exe = std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "dirlens".to_string());
    let json_block = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "dirlens": { "command": exe, "args": ["--mcp"] }
        }
    }))
    .unwrap_or_default();

    println!("{}", tr("dirlens MCP setup", "dirlens MCP セットアップ"));
    println!();
    println!("{}: {}", tr("binary", "バイナリ"), exe);
    println!();

    if host == "all" || host == "claude-code" {
        println!("── Claude Code ──────────────────────────────────");
        println!(
            "  {}",
            tr(
                "run this one-liner in your terminal:",
                "ターミナルで次の1行を実行:"
            )
        );
        println!();
        println!("  claude mcp add dirlens -s user -- \"{}\" --mcp", exe);
        println!();
        println!(
            "  {}",
            tr(
                "same command whether Claude Code runs in a terminal or its Mac/Windows desktop app \
                 (the desktop app reads the same config; no separate GUI step exists for custom MCP servers)",
                "Claude Code をターミナルで使う場合も Mac/Windows デスクトップアプリで使う場合も同じコマンドでよい\
                 （デスクトップアプリも同じ設定を読むため、独自MCPサーバー用のGUI手順は別途無い）"
            )
        );
        println!();
    }
    if host == "all" || host == "claude-desktop" {
        println!("── Claude Desktop ───────────────────────────────");
        println!(
            "  {}",
            tr(
                "add the JSON below to claude_desktop_config.json:",
                "下の JSON を claude_desktop_config.json に追記:"
            )
        );
        println!("    macOS:   ~/Library/Application Support/Claude/claude_desktop_config.json");
        println!("    Windows: %APPDATA%\\Claude\\claude_desktop_config.json");
        println!("    Linux:   ~/.config/Claude/claude_desktop_config.json");
        println!();
    }
    if host == "all" || host == "cursor" {
        println!("── Cursor ───────────────────────────────────────");
        println!(
            "  {}",
            tr(
                "add the JSON below to ~/.cursor/mcp.json (global) or .cursor/mcp.json (per project):",
                "下の JSON を ~/.cursor/mcp.json（全体）か .cursor/mcp.json（プロジェクト単位）に追記:"
            )
        );
        println!(
            "  {}",
            tr(
                "note: the path below is specific to this machine. If .cursor/mcp.json is committed and shared with teammates, each teammate must substitute their own absolute path.",
                "注意: 下のパスはこのマシン固有。.cursor/mcp.json をコミットしてチームで共有する場合、各メンバーが自分の絶対パスに置き換える必要がある。"
            )
        );
        println!();
    }
    if host != "claude-code" {
        for line in json_block.lines() {
            println!("  {}", line);
        }
        println!();
    }
    println!(
        "{}: analyze, tree, outline, imports, focus, todos, since, history, api_diff",
        tr("tools provided", "提供ツール")
    );
    println!(
        "{}",
        tr(
            "(restart the host app after editing its config)",
            "（設定ファイルを編集した場合はホストアプリを再起動してください）"
        )
    );
}

/// stdio で MCP サーバーを起動する（stdin が閉じるまでブロック）。
pub fn serve() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            respond_err(&mut stdout, Value::Null, -32700, "parse error");
            continue;
        };
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        match method {
            "initialize" => respond(
                &mut stdout,
                id,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "dirlens", "version": env!("CARGO_PKG_VERSION")}
                }),
            ),
            "notifications/initialized" | "notifications/cancelled" => {} // 通知には応答しない
            "ping" => respond(&mut stdout, id, json!({})),
            "tools/list" => respond(&mut stdout, id, json!({"tools": tool_defs()})),
            "tools/call" => {
                let params = msg.get("params").and_then(|p| p.as_object());
                let name = params
                    .and_then(|p| p.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("");
                let empty = Map::new();
                let arguments = params
                    .and_then(|p| p.get("arguments"))
                    .and_then(|a| a.as_object())
                    .unwrap_or(&empty);
                // 1 回のツール呼び出しで想定外の panic が起きても、サーバープロセス
                // ごと落とさずエラー応答に変える（落ちるとホスト側で以後の全ツールが
                // 使えなくなり、セッションの再起動が必要になる）
                let (text, is_error) = std::panic::catch_unwind(
                    std::panic::AssertUnwindSafe(|| run_tool(name, arguments)),
                )
                .unwrap_or_else(|_| {
                    (
                        format!("error: internal error while running '{}' (see server stderr)", name),
                        true,
                    )
                });
                respond(
                    &mut stdout,
                    id,
                    json!({
                        "content": [{"type": "text", "text": text}],
                        "isError": is_error
                    }),
                );
            }
            _ => {
                if !id.is_null() {
                    respond_err(&mut stdout, id, -32601, "method not found");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `analyze`（--agent --json 相当）はツリー本体のファイルに tokens/outline/git
    /// 等の注釈が付くはず。`run_dirlens` を素の `dirlens_core::run` から
    /// prepare+envcfg::apply+execute の手動シーケンスへ切り替えた際、
    /// `Args::merge_aliases()`（--agent 等のフラグ束展開）の呼び出しを一度
    /// 忘れ、capabilities は出るのにツリー本体の注釈が一切付かなくなる回帰が
    /// 実際に起きた。その再発を防ぐ回帰テスト。
    #[test]
    fn analyze_tool_annotates_tree_with_heavy_extras() {
        let mut args_val = Map::new();
        args_val.insert("path".into(), json!(env!("CARGO_MANIFEST_DIR")));
        args_val.insert("depth".into(), json!(1));

        let (text, is_error) = run_tool("analyze", &args_val);
        assert!(!is_error, "analyze tool call failed: {text}");

        let v: Value = serde_json::from_str(&text).expect("analyze must return valid JSON");
        let children = v["children"].as_array().expect("children must be an array");
        assert!(!children.is_empty(), "expected at least one child entry");

        let file_with_tokens = children.iter().find(|c| {
            c.get("type").and_then(|t| t.as_str()) == Some("file")
                && c.get("tokens").map(|t| !t.is_null()).unwrap_or(false)
        });
        assert!(
            file_with_tokens.is_some(),
            "expected at least one file child with a non-null 'tokens' annotation \
             (merge_aliases() must run so --agent's implied -T/-O/-H/... take effect); got: {}",
            serde_json::to_string_pretty(&v).unwrap()
        );

        let file_with_outline = children.iter().find(|c| c.get("outline").is_some());
        assert!(
            file_with_outline.is_some(),
            "expected at least one file child with an 'outline' annotation"
        );
    }

    /// estimate が見積もり表に届く前に失敗しても（例: 存在しないパス）、エラー応答に
    /// ホスト応答上限が含まれる。
    #[test]
    fn analyze_estimate_error_still_reports_host_cap() {
        let mut args_val = Map::new();
        args_val.insert("path".into(), json!("/definitely/not/a/real/dirlens/path"));
        args_val.insert("estimate".into(), json!(true));
        let (text, is_error) = run_tool("analyze", &args_val);
        assert!(is_error, "expected an error for a missing path: {text}");
        assert!(text.contains("host response cap"), "cap note missing: {text}");
    }
}
