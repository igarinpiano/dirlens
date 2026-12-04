//! JSON レンダラ。dirlens.py の build_json_tree / project_summary の等価移植。
//! 出力は json.dumps(..., ensure_ascii=False, indent=2) と同一（キー順は挿入順）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::analysis::extras::{file_extras, reading_order_candidates};
use crate::cfg::Cfg;
use crate::filter::{filter_entries, has_content, sort_entries};
use crate::fmt::{fmt_size, splitext};
use crate::gitignore::{extend_pats, relpath_slash};
use crate::provider::{Entry, FsProvider};
use crate::session::Session;

#[derive(Debug, Default)]
pub struct JsonStats {
    pub tokens: i64,
    pub todo_total: u64,
    pub todo_samples: Vec<(String, usize, String, String)>,
    /// 拡張子 → (ファイル数, 行数, トークン数)。-T 時のみ集計（非 compat の出力用）。
    pub lang_stats: indexmap::IndexMap<String, (u64, i64, i64)>,
    /// 長大関数の候補（行数, "rel:name"）。-O 時のみ集計。
    pub long_funcs: Vec<(u32, String)>,
}

/// -l（follow_syms）で symlink 先ディレクトリをディレクトリとして辿るか。
/// テキストレンダラと同じ規則。dirlens.py は JSON / HTML ではこれを辿らず
/// 「ファイル」扱いで出力していた（item_count の dirs とも食い違う）ため、
/// 互換モード（suppress_notes）だけは旧挙動を保つ（DELTAS §26）。
pub(crate) fn follows_as_dir(cfg: &Cfg, entry: &Entry) -> bool {
    entry.is_dir_nofollow
        || (cfg.follow_syms && !cfg.suppress_notes && entry.is_symlink && entry.is_dir_follow)
}

fn build_json_tree<F: FsProvider>(
    sess: &Session<F>,
    path: &Path,
    depth: i64,
    cfg: &Cfg,
    active_pats: &Arc<Vec<String>>,
    stats: &mut JsonStats,
    seen: Option<&HashSet<PathBuf>>,
) -> Value {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    // ディレクトリの path もファイルと同じ "/" 区切りにする（Windows で "src\\lib"
    // になりファイル側の "src/lib/a.ts" と食い違っていた）。互換モードは
    // dirlens.py（os.path.relpath）と同じ OS 区切りのまま
    let path_str = if path == cfg.root.as_path() {
        ".".to_string()
    } else if cfg.suppress_notes {
        crate::gitignore::relpath(path, &cfg.root)
    } else {
        relpath_slash(path, &cfg.root)
    };
    // symlink 先ディレクトリ（-l）のリンク情報。ファイルの "symlink" と同じ形
    let link_target = if path != cfg.root.as_path() && cfg.follow_syms && !cfg.suppress_notes {
        sess.fs
            .stat(path, false)
            .filter(|st| st.mode & 0o170000 == 0o120000)
            .map(|_| sess.fs.read_link(path))
    } else {
        None
    };
    // 循環 symlink: テキストの "[cyclic link]" に相当。中身は辿らない
    let Some(seen_owned) = crate::filter::enter_dir(sess, path, cfg, seen) else {
        let (sz, sz_err) = sess.dir_size(path);
        let mut obj = Map::new();
        obj.insert("name".into(), json!(name));
        obj.insert("type".into(), json!("directory"));
        obj.insert("size".into(), json!(sz));
        obj.insert("size_human".into(), json!(fmt_size(sz, sz_err)));
        obj.insert("path".into(), json!(path_str));
        obj.insert(
            "symlink".into(),
            json!({"target": link_target.flatten(), "broken": false, "cyclic": true}),
        );
        obj.insert("children".into(), Value::Array(Vec::new()));
        return Value::Object(obj);
    };
    let cur_pats = extend_pats(sess, active_pats, path, cfg);
    let filtered = filter_entries(sess, path, cfg, &cur_pats);
    let denied = filtered.is_none();
    let (mut dirs, mut files) = filtered.unwrap_or((Vec::new(), Vec::new()));
    if cfg.prune {
        dirs.retain(|d| has_content(sess, &d.path, depth + 1, cfg, &cur_pats));
    }
    sort_entries(sess, &mut dirs, &mut files, cfg);
    let (sz, sz_err) = sess.dir_size(path);

    let n_dirs = dirs.len();
    let n_files = files.len();

    let mut children: Vec<Value> = Vec::new();
    let within_depth = cfg.max_depth.map(|md| depth < md).unwrap_or(true);
    if within_depth {
        let combined: Vec<Entry> = if cfg.files_first {
            files.into_iter().chain(dirs).collect()
        } else {
            dirs.into_iter().chain(files).collect()
        };
        for entry in combined {
            if follows_as_dir(cfg, &entry) {
                children.push(build_json_tree(
                    sess,
                    &entry.path,
                    depth + 1,
                    cfg,
                    &cur_pats,
                    stats,
                    seen_owned.as_ref(),
                ));
            } else {
                let f_st = sess.fs.stat(&entry.path, true);
                let f_sz = f_st.map(|s| s.size).unwrap_or(0);
                let rel = relpath_slash(&entry.path, &cfg.root);
                let extras = if cfg.has_extras {
                    file_extras(sess, &entry, &rel, cfg)
                } else {
                    Default::default()
                };

                let mut obj = Map::new();
                obj.insert("name".into(), json!(entry.name));
                obj.insert("type".into(), json!("file"));
                obj.insert("size".into(), json!(f_sz));
                obj.insert("size_human".into(), json!(fmt_size(f_sz, false)));
                let (_, ext_raw) = splitext(&entry.name);
                obj.insert("ext".into(), json!(ext_raw.to_lowercase()));
                obj.insert("path".into(), json!(rel));
                // シンボリックリンクはテキストの「name → target」表示と同じ情報を
                // JSON にも渡す（broken = リンク先が存在しない dangling）。
                // Python 版に無いフィールドのため compat モードでは出さない
                if entry.is_symlink && !cfg.suppress_notes {
                    obj.insert(
                        "symlink".into(),
                        json!({
                            "target": sess.fs.read_link(&entry.path),
                            "broken": f_st.is_none(),
                        }),
                    );
                }

                if cfg.show_tokens {
                    obj.insert("tokens".into(), json!(extras.tokens));
                    // 5MB 打ち切りの比例概算（BPE 正確値ではない）ことを明示する。
                    // Python 版に無いフィールドのため compat モードでは出さない
                    if extras.tokens_estimated && !cfg.suppress_notes {
                        obj.insert("tokens_estimated".into(), json!(true));
                    }
                    obj.insert("lines".into(), json!(extras.lines));
                    if let Some(t) = extras.tokens {
                        stats.tokens += t;
                        let (_, ext_raw2) = splitext(&entry.name);
                        let ext2 = ext_raw2.to_lowercase();
                        let key = if ext2.is_empty() { "(no ext)".to_string() } else { ext2 };
                        let agg = stats.lang_stats.entry(key).or_insert((0, 0, 0));
                        agg.0 += 1;
                        agg.1 += extras.lines.unwrap_or(0);
                        agg.2 += t;
                    }
                }
                if cfg.show_status {
                    obj.insert(
                        "git_status".into(),
                        cfg.status_map
                            .get(&rel)
                            .map(|xy| json!(xy.trim()))
                            .unwrap_or(Value::Null),
                    );
                }
                if cfg.show_git {
                    let g = extras.git.as_ref().map(|g| {
                        let mut m = Map::new();
                        m.insert("hash".into(), json!(g.hash));
                        m.insert("date".into(), json!(g.date));
                        m.insert("author".into(), json!(g.author));
                        m.insert("subject".into(), json!(g.subject));
                        Value::Object(m)
                    });
                    obj.insert("git".into(), g.unwrap_or(Value::Null));
                }
                if cfg.show_todo {
                    let todos: Vec<Value> = extras
                        .todos
                        .iter()
                        .map(|(ln, k, s)| {
                            let mut m = Map::new();
                            m.insert("line".into(), json!(ln));
                            m.insert("kind".into(), json!(k));
                            m.insert("text".into(), json!(s));
                            Value::Object(m)
                        })
                        .collect();
                    stats.todo_total += extras.todos.len() as u64;
                    for item in extras.todos.iter().take(3) {
                        if stats.todo_samples.len() < 20 {
                            stats.todo_samples.push((
                                rel.clone(),
                                item.0,
                                item.1.clone(),
                                item.2.clone(),
                            ));
                        }
                    }
                    obj.insert("todos".into(), Value::Array(todos));
                }
                if cfg.show_tests {
                    // テスト検知の対象外（.html / .md 等）は true/false どちらも
                    // 誤解を招くため null（判定対象外）を返す。compat モードは
                    // Python 版と同じ常時 bool。
                    let applies = crate::analysis::index::test_detection_applies(
                        &entry.name,
                        cfg.enhanced_analysis,
                    );
                    obj.insert(
                        "has_test".into(),
                        if !cfg.suppress_notes && !applies {
                            Value::Null
                        } else {
                            json!(!extras.no_test)
                        },
                    );
                }
                if cfg.show_entry {
                    obj.insert("is_entry".into(), json!(extras.is_entry));
                }
                if cfg.show_config {
                    obj.insert("is_config".into(), json!(extras.is_config));
                }
                if cfg.show_outline {
                    if let Some(items) = &extras.outline {
                        for it in items {
                            if let Some((a, b)) = it.span {
                                if it.kind != "class" && it.kind != "struct" && b > a {
                                    stats
                                        .long_funcs
                                        .push((b - a + 1, format!("{}:{}", rel, it.qualified_name())));
                                }
                            }
                        }
                        if stats.long_funcs.len() > 512 {
                            stats.long_funcs.sort_by(|x, y| y.0.cmp(&x.0));
                            stats.long_funcs.truncate(16);
                        }
                    }
                    let v = match &extras.outline {
                        None => Value::Null,
                        Some(items) => Value::Array(
                            items
                                .iter()
                                .map(|it| {
                                    let mut m = Map::new();
                                    m.insert("kind".into(), json!(it.kind));
                                    m.insert("name".into(), json!(it.name));
                                    m.insert("public".into(), json!(it.public));
                                    // doc / lines / parent は Python 版に無いフィールドの
                                    // ため compat モードでは出さない（バイト一致維持）
                                    if !cfg.suppress_notes {
                                        if let Some(doc) = &it.doc {
                                            m.insert("doc".into(), json!(doc));
                                        }
                                        if let Some((a, b)) = it.span {
                                            m.insert("lines".into(), json!([a, b]));
                                        }
                                        if let Some(p) = &it.parent {
                                            m.insert("parent".into(), json!(p));
                                        }
                                    }
                                    Value::Object(m)
                                })
                                .collect(),
                        ),
                    };
                    obj.insert("outline".into(), v);
                    // "ast" か "regex"（縮退・取得漏れがありうる）か。
                    // Python 版に無いフィールドのため compat モードでは出さない
                    if let Some(method) = extras.outline_method.filter(|_| !cfg.suppress_notes) {
                        obj.insert("outline_method".into(), json!(method));
                    }
                }
                if cfg.show_imports {
                    obj.insert("imports".into(), json!(extras.imports));
                    obj.insert("imported_by".into(), json!(extras.imported_by));
                    obj.insert("external_imports".into(), json!(extras.external_imports));
                }

                children.push(Value::Object(obj));
            }
        }
    }

    let mut obj = Map::new();
    obj.insert("name".into(), json!(name));
    obj.insert("type".into(), json!("directory"));
    obj.insert("size".into(), json!(sz));
    obj.insert("size_human".into(), json!(fmt_size(sz, sz_err)));
    obj.insert("path".into(), json!(path_str));
    if let Some(target) = link_target {
        obj.insert("symlink".into(), json!({"target": target, "broken": false}));
    }
    let mut ic = Map::new();
    ic.insert("dirs".into(), json!(n_dirs));
    ic.insert("files".into(), json!(n_files));
    ic.insert("permission_denied".into(), json!(denied));
    obj.insert("item_count".into(), Value::Object(ic));
    // -L の深さ打ち切りで children を省略したディレクトリには明示マーカーを
    // 付ける（item_count と children の食い違いを照合しなくても分かるように）。
    // Python 版に無いフィールドのため compat モードでは出さない
    if !within_depth && n_dirs + n_files > 0 && !cfg.suppress_notes {
        obj.insert("truncated".into(), json!(true));
    }
    obj.insert("children".into(), Value::Array(children));
    Value::Object(obj)
}

/// `--json` 出力スキーマの版数。フィールド追加は後方互換、
/// 改名・削除・型変更時にインクリメントする（安定した公開契約・spec §8）。
pub const SCHEMA_VERSION: u32 = 1;

/// JSON 出力全体（project_summary を含む）を文字列で返す（末尾改行つき）。
pub fn render_json<F: FsProvider>(
    sess: &Session<F>,
    cfg: &Cfg,
    active_pats: &Arc<Vec<String>>,
    probe: &crate::check::EnvProbe,
) -> String {
    let mut stats = JsonStats::default();
    let mut tree = build_json_tree(sess, &cfg.root, 0, cfg, active_pats, &mut stats, None);

    // -L 指定時も project_summary / language_breakdown / longest_functions は
    // プロジェクト全体を反映する（テキストレンダラと同じ全階層スキャン）。
    if crate::render_text::deep_stats_wanted(cfg) {
        let mut full = crate::render_text::TextStats::default();
        crate::render_text::collect_deep_stats(sess, &cfg.root, cfg, &mut full, active_pats, None);
        stats.tokens = full.tokens;
        stats.lang_stats = full.lang_stats;
        stats.todo_total = full.todo_total;
        stats.todo_samples = full.todo_samples;
        stats.long_funcs = full.long_funcs;
    }

    if cfg.has_extras {
        let most_depended: Value = if cfg.show_imports && !cfg.imported_by_map.is_empty() {
            let mut items: Vec<(&String, usize)> = cfg
                .imported_by_map
                .iter()
                .map(|(k, v)| (k, v.len()))
                .collect();
            items.sort_by(|a, b| b.1.cmp(&a.1));
            Value::Array(
                items
                    .into_iter()
                    .take(10)
                    .map(|(p, n)| {
                        let mut m = Map::new();
                        m.insert("path".into(), json!(p));
                        m.insert("used_by_count".into(), json!(n));
                        Value::Object(m)
                    })
                    .collect(),
            )
        } else {
            Value::Null
        };

        let hotspots: Value = if cfg.show_git && !cfg.git_change_counts.is_empty() {
            let mut items: Vec<(&String, u64)> = cfg
                .git_change_counts
                .iter()
                .map(|(k, v)| (k, *v))
                .collect();
            items.sort_by(|a, b| b.1.cmp(&a.1));
            Value::Array(
                items
                    .into_iter()
                    .take(10)
                    .map(|(p, n)| {
                        let mut m = Map::new();
                        m.insert("path".into(), json!(p));
                        m.insert("change_count".into(), json!(n));
                        Value::Object(m)
                    })
                    .collect(),
            )
        } else {
            Value::Null
        };

        let reading_order: Value = if cfg.show_entry
            && cfg.show_imports
            && (!cfg.entry_set.is_empty() || !cfg.imported_by_map.is_empty())
        {
            json!(reading_order_candidates(cfg, 5, 8))
        } else {
            Value::Null
        };

        let mut ps = Map::new();
        ps.insert(
            "estimated_tokens".into(),
            if cfg.show_tokens { json!(stats.tokens) } else { Value::Null },
        );
        ps.insert(
            "todo_count".into(),
            if cfg.show_todo { json!(stats.todo_total) } else { Value::Null },
        );
        ps.insert(
            "missing_tests_count".into(),
            if cfg.show_tests { json!(cfg.untested_set.len()) } else { Value::Null },
        );
        ps.insert(
            "entry_points_count".into(),
            if cfg.show_entry { json!(cfg.entry_set.len()) } else { Value::Null },
        );
        ps.insert(
            "config_files_count".into(),
            if cfg.show_config { json!(cfg.config_set.len()) } else { Value::Null },
        );
        ps.insert(
            "git_available".into(),
            if cfg.show_git { json!(!cfg.git_map.is_empty()) } else { Value::Null },
        );
        ps.insert("most_depended_on".into(), most_depended);
        ps.insert("hotspots".into(), hotspots);
        ps.insert(
            "circular_dependencies".into(),
            if cfg.show_imports && !cfg.cycles.is_empty() {
                json!(cfg.cycles)
            } else if cfg.show_imports {
                json!([] as [i32; 0])
            } else {
                Value::Null
            },
        );
        ps.insert("reading_order_candidates".into(), reading_order);
        if let Value::Object(map) = &mut tree {
            map.insert("project_summary".into(), Value::Object(ps));
        }
    }

    // schema_version（先頭キー）と --agent 用メタブロック。
    // DIRLENS_COMPAT=python（suppress_notes）では Python 版とのバイト一致のため出さない。
    tree = match tree {
        Value::Object(map) if !cfg.suppress_notes => {
            let mut wrapped = Map::new();
            wrapped.insert("schema_version".into(), json!(SCHEMA_VERSION));
            for (k, v) in map {
                wrapped.insert(k, v);
            }
            // 言語別統計・長大関数（Python 版に無い追加集計。compat では出さない）
            if cfg.show_tokens && !stats.lang_stats.is_empty() {
                let mut items: Vec<(&String, &(u64, i64, i64))> =
                    stats.lang_stats.iter().collect();
                items.sort_by(|a, b| b.1 .2.cmp(&a.1 .2));
                wrapped.insert(
                    "language_breakdown".into(),
                    Value::Array(
                        items
                            .into_iter()
                            .map(|(ext, (files, lines, tokens))| {
                                json!({"ext": ext, "files": files, "lines": lines, "tokens": tokens})
                            })
                            .collect(),
                    ),
                );
            }
            if cfg.show_outline && !stats.long_funcs.is_empty() {
                let mut lf = stats.long_funcs.clone();
                lf.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| x.1.cmp(&y.1)));
                wrapped.insert(
                    "longest_functions".into(),
                    Value::Array(
                        lf.iter()
                            .take(10)
                            .map(|(n, name)| json!({"lines": n, "symbol": name}))
                            .collect(),
                    ),
                );
            }
            // 構造化エラー: 部分的に取得できなかった情報を機械可読で示す
            let mut errors: Vec<Value> = Vec::new();
            if cfg.show_git && cfg.git_map.is_empty() {
                errors.push(json!({
                    "code": "git_log_unavailable",
                    "message": "commit info unavailable (not a git repository, or git not installed)"
                }));
            }
            if cfg.use_gitignore && cfg.gitignore_tier == Some("builtin") {
                // git 自体が無い場合と、git はあるが対象が git repo ではない場合とで
                // メッセージを分ける（後者は dirlens/環境の能力不足ではなく対象
                // ディレクトリの事実なので「unavailable」と言い切らない）。
                let message = if probe.git_available {
                    "gitignore uses the builtin matcher (this target isn't a git repository yet; git itself is available — git init would enable exact matching via git check-ignore)"
                } else {
                    "gitignore uses the builtin matcher (git check-ignore unavailable: git not installed)"
                };
                errors.push(json!({
                    "code": "gitignore_degraded",
                    "message": message
                }));
            }
            if cfg.root_ignored {
                errors.push(json!({
                    "code": "root_gitignored",
                    "message": "the scan root itself is gitignored — its contents are hidden by the gitignore filter (drop -G, or pass include_ignored via MCP, to list them)"
                }));
            }
            wrapped.insert("errors".into(), Value::Array(errors));
            if cfg.agent {
                wrapped.insert(
                    "capabilities".into(),
                    crate::check::capabilities_json(cfg, probe),
                );
                let mut analysis = Map::new();
                analysis.insert(
                    "gitignore_tier".into(),
                    match cfg.gitignore_tier {
                        Some(t) => json!(t),
                        None => Value::Null,
                    },
                );
                analysis.insert(
                    "outline".into(),
                    json!(if cfg.enhanced_analysis {
                        "ast+regex-fallback"
                    } else {
                        "regex"
                    }),
                );
                analysis.insert(
                    "imports".into(),
                    json!(if cfg.enhanced_analysis {
                        "ast+manifest"
                    } else {
                        "regex"
                    }),
                );
                analysis.insert("tokens".into(), json!(crate::check::tokens_mode(cfg)));
                // ディレクトリの size/size_human は常にディスク上の生サイズで、
                // -G（gitignore 除外）の影響を受けない（du 相当・旧版から一貫）
                analysis.insert(
                    "dir_sizes".into(),
                    json!("raw-disk (gitignore not applied)"),
                );
                wrapped.insert("analysis".into(), Value::Object(analysis));
            }
            Value::Object(wrapped)
        }
        other => other,
    };

    let mut s = serde_json::to_string_pretty(&tree).unwrap_or_default();
    s.push('\n');
    s
}
