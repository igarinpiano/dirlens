//! 実バイナリを起動して確認する回帰テスト（BUG_REPORT 対応分）。

use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dirlens_cli_reg_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn dirlens(cwd: &Path, args: &[&str]) -> (String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_dirlens"))
        .args(args)
        .arg("--no-config")
        .current_dir(cwd)
        .env("DIRLENS_CACHE", "off")
        .env("DIRLENS_GITIGNORE", "builtin")
        .output()
        .expect("spawn dirlens");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// --compare -G: 比較先（B）のルート .gitignore も B 側に適用される
/// （以前は A の無視パターンを使い回し、B 直下の .gitignore が読まれなかった）。
#[test]
fn compare_applies_each_trees_own_gitignore() {
    let root = temp_dir("compare");
    let a = root.join("a");
    let b = root.join("b");
    for (dir, only) in [(&a, "a_only.txt"), (&b, "b_only.txt")] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(".gitignore"), format!("{}\n", only)).unwrap();
        std::fs::write(dir.join(only), "x").unwrap();
        std::fs::write(dir.join("common.txt"), "same").unwrap();
    }
    for (cwd, other) in [(&a, &b), (&b, &a)] {
        let (out, err) = dirlens(cwd, &["-G", "--compare", other.to_str().unwrap()]);
        assert!(!out.contains("a_only.txt"), "{}{}", out, err);
        assert!(!out.contains("b_only.txt"), "{}{}", out, err);
        assert!(out.contains("No differences found."), "{}{}", out, err);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// バイナリ拡張子でも中身がテキストならトークン・TODO を数える。
#[test]
fn disguised_text_with_binary_extension_is_analyzed() {
    let root = temp_dir("sniff");
    std::fs::write(root.join("payload.png"), "# TODO: hidden\nhello world\n").unwrap();
    std::fs::write(root.join("real.png"), b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
    let (out, err) = dirlens(&root, &["-T", "-K", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}{err}"));
    let child = |name: &str| {
        v["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .cloned()
            .unwrap()
    };
    assert!(child("payload.png")["tokens"].as_i64().unwrap_or(0) > 0);
    assert!(child("real.png")["tokens"].is_null());
    let _ = std::fs::remove_dir_all(&root);
}

/// 不正な DIRLENS_MAX_FILE_BYTES は警告を出し、固定の 5MB ではなく
/// 未指定時と同じ上限（メモリ量に応じた動的値）になる。
#[test]
fn invalid_max_file_bytes_warns_and_matches_unset_limit() {
    let root = temp_dir("maxbytes");
    let run = |val: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dirlens"));
        cmd.args(["--check", "--json", "--no-config"]).current_dir(&root);
        cmd.env_remove("DIRLENS_MAX_FILE_BYTES").env_remove("DIRLENS_COMPAT");
        if let Some(v) = val {
            cmd.env("DIRLENS_MAX_FILE_BYTES", v);
        }
        let out = cmd.output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        (
            v["capabilities"]["max_file_bytes"].clone(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (unset, _) = run(None);
    let (bad, warn) = run(Some("12MB"));
    assert_eq!(bad, unset);
    assert!(warn.contains("invalid DIRLENS_MAX_FILE_BYTES"), "{}", warn);
    let _ = std::fs::remove_dir_all(&root);
}

/// 永続トークンキャッシュのキーは (rel, size, mtime, 方式, 読み込み上限)。
/// - (size, mtime) が同じなら内容に関わらずキャッシュが使われる（＝本当に参照されている）
/// - 同じサイズのまま内容を書き換えても、mtime が変われば再計算される
#[test]
fn token_cache_is_keyed_on_mtime_even_when_size_is_unchanged() {
    use std::time::{Duration, SystemTime};

    let root = temp_dir("cache_mtime");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let file = proj.join("f.txt");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let write = |content: &str, mtime: SystemTime| {
        std::fs::write(&file, content).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    };
    let tokens = |extra: &[&str]| -> i64 {
        let out = Command::new(env!("CARGO_BIN_EXE_dirlens"))
            .args(["-T", "--json", "--no-config"])
            .args(extra)
            .arg(&proj)
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env_remove("DIRLENS_CACHE")
            .env_remove("DIRLENS_COMPAT")
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["children"][0]["tokens"].as_i64().unwrap()
    };

    // 同じバイト数でトークン数が大きく異なる2つの内容
    let a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n";
    let b = "a b c d e f g h i j k l m n o p q r s t\n";
    assert_eq!(a.len(), b.len());

    write(a, t0);
    let tok_a = tokens(&[]);
    write(b, t0);
    let tok_b_fresh = tokens(&["--no-cache"]);
    assert_ne!(tok_a, tok_b_fresh, "test contents must differ in token count");

    // (size, mtime) 不変 → キャッシュ値（a のトークン数）がそのまま使われる
    assert_eq!(tokens(&[]), tok_a, "cache must be consulted when size and mtime are unchanged");

    // 同サイズ・mtime だけ進める → 再計算される
    write(b, t0 + Duration::from_secs(10));
    assert_eq!(tokens(&[]), tok_b_fresh, "same-size edit with a new mtime must invalidate the cache");

    // mtime のサブ秒差（ナノ秒精度のキー）でも再計算される
    write(a, t0 + Duration::from_secs(10) + Duration::from_millis(1));
    assert_eq!(tokens(&[]), tok_a);

    let _ = std::fs::remove_dir_all(&root);
}

/// 時間制限付きで実行する（無限ループの回帰をテストのハングではなく失敗にする）。
#[cfg(unix)]
fn dirlens_timeout(cwd: &Path, args: &[&str]) -> (String, String) {
    use std::io::Read;
    use std::time::{Duration, Instant};
    let mut child = Command::new(env!("CARGO_BIN_EXE_dirlens"))
        .args(args)
        .arg("--no-config")
        .current_dir(cwd)
        .env("DIRLENS_CACHE", "off")
        .env("DIRLENS_GITIGNORE", "builtin")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn dirlens");
    // パイプが詰まらないよう出力は別スレッドで読む
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let to = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let te = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if start.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("dirlens {:?} did not finish within 30s (symlink cycle?)", args);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    (to.join().unwrap(), te.join().unwrap())
}

/// -l（シンボリックリンク追跡）で自己参照リンクがあっても、フラットな
/// 走査モード（--csv / --top / --dupes / --json / --html）が終了する。
/// 以前は循環検出が木表示にしか無く、これらは無限に再帰していた。
#[cfg(unix)]
#[test]
fn follow_symlinks_cycle_terminates_in_every_mode() {
    let root = temp_dir("cycle");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/a.py"), "def f():\n    pass\n").unwrap();
    std::os::unix::fs::symlink("..", root.join("sub/loop")).unwrap();
    for args in [
        &["-l", "--csv"][..],
        &["-l", "--top", "5"][..],
        &["-l", "--dupes"][..],
        &["-l", "--json"][..],
        &["-l", "--mermaid"][..],
    ] {
        let (out, err) = dirlens_timeout(&root, args);
        assert!(!out.is_empty(), "{:?}: {}", args, err);
    }
    // JSON ではリンク先ディレクトリがディレクトリとして出て、循環は印付きで止まる
    let (out, err) = dirlens_timeout(&root, &["-l", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}{err}"));
    let sub = v["children"].as_array().unwrap().iter().find(|c| c["name"] == "sub").unwrap();
    let lp = sub["children"].as_array().unwrap().iter().find(|c| c["name"] == "loop").unwrap();
    assert_eq!(lp["type"], "directory", "{}", lp);
    assert_eq!(lp["symlink"]["cyclic"], true, "{}", lp);
    let _ = std::fs::remove_dir_all(&root);
}

/// --dupes: 同じ実体を指すシンボリックリンクは重複として数えない。
#[cfg(unix)]
#[test]
fn dupes_ignores_symlink_aliases() {
    let root = temp_dir("dupes");
    std::fs::write(root.join("a.txt"), "same content here\n").unwrap();
    std::os::unix::fs::symlink("a.txt", root.join("link.txt")).unwrap();
    let (out, err) = dirlens_timeout(&root, &["-l", "--dupes"]);
    assert!(!out.contains("link.txt"), "{}{}", out, err);
    std::fs::write(root.join("b.txt"), "same content here\n").unwrap();
    let (out, err) = dirlens_timeout(&root, &["-l", "--dupes"]);
    assert!(out.contains("a.txt") && out.contains("b.txt"), "{}{}", out, err);
    assert!(out.contains("1 group"), "{}{}", out, err);
    let _ = std::fs::remove_dir_all(&root);
}

/// --budget を -m（Markdown）と併用しても、木を削る際にルート行を落とさない。
#[test]
fn budget_with_markdown_keeps_root_line() {
    let root = temp_dir("budget_md");
    for i in 0..60 {
        let d = root.join(format!("d{}", i % 6));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(format!("file_with_long_name_{}.txt", i)), "x").unwrap();
    }
    let name = root.file_name().unwrap().to_str().unwrap().to_string();
    let (out, err) = dirlens(&root, &["-m", "--budget", "60", "-n"]);
    let mut lines = out.lines();
    assert_eq!(lines.next(), Some("```"), "{}{}", out, err);
    assert!(lines.next().unwrap_or("").starts_with(&name), "{}{}", out, err);
    let _ = std::fs::remove_dir_all(&root);
}

/// --since / --status: 未追跡ファイルしか無い新規ディレクトリの中身も対象になる。
/// 以前は `git status --porcelain` が既定で "?? newdir/" の 1 行に集約するため、
/// 新規ディレクトリのファイルが --since のツリーから丸ごと消え、--status の
/// マーク（[??]）も付かなかった。
#[test]
fn since_and_status_include_files_in_untracked_directories() {
    let root = temp_dir("untracked_dir");
    let git = |args: &[&str]| {
        Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
            .args(args)
            .current_dir(&root)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    if !git(&["init", "-q"]) {
        eprintln!("git unavailable; skipping");
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    std::fs::write(root.join("tracked.txt"), "x\n").unwrap();
    assert!(git(&["add", "tracked.txt"]));
    assert!(git(&["commit", "-q", "-m", "init"]));
    std::fs::create_dir_all(root.join("newdir/sub")).unwrap();
    std::fs::write(root.join("newdir/a.py"), "def a():\n    pass\n").unwrap();
    std::fs::write(root.join("newdir/sub/b.py"), "def b():\n    pass\n").unwrap();

    fn files(v: &serde_json::Value, out: &mut Vec<serde_json::Value>) {
        if v["type"] == "file" {
            out.push(v.clone());
        }
        if let Some(children) = v["children"].as_array() {
            for c in children {
                files(c, out);
            }
        }
    }
    let parse = |out: &str, err: &str| -> Vec<serde_json::Value> {
        let v: serde_json::Value =
            serde_json::from_str(out).unwrap_or_else(|e| panic!("{e}: {out}{err}"));
        let mut fs = Vec::new();
        files(&v, &mut fs);
        fs
    };

    let (out, err) = dirlens(&root, &["--since", "HEAD", "--json"]);
    let paths: Vec<String> = parse(&out, &err)
        .iter()
        .filter_map(|f| f["path"].as_str().map(str::to_string))
        .collect();
    for want in ["newdir/a.py", "newdir/sub/b.py"] {
        assert!(paths.iter().any(|p| p == want), "--since missing {want}: {out}{err}");
    }

    let (out, err) = dirlens(&root, &["--status", "--json"]);
    let fs = parse(&out, &err);
    for want in ["newdir/a.py", "newdir/sub/b.py"] {
        let f = fs
            .iter()
            .find(|f| f["path"] == want)
            .unwrap_or_else(|| panic!("{want} not listed: {out}{err}"));
        assert_eq!(f["git_status"], "??", "{want}: {out}{err}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
