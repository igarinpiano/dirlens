//! FsProvider / GitProvider / ClipboardProvider の std 実装（native）。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

use dirlens_core::provider::{ClipboardProvider, Entry, FsProvider, GitProvider, StatInfo};

pub struct StdFs;

fn systime_to_f64(t: std::time::SystemTime) -> f64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    }
}

impl FsProvider for StdFs {
    fn scan_dir(&self, path: &Path) -> Result<Vec<Entry>, ()> {
        let rd = std::fs::read_dir(path).map_err(|_| ())?;
        let mut out = Vec::new();
        for ent in rd {
            let ent = ent.map_err(|_| ())?;
            let p = ent.path();
            let name = ent.file_name().to_string_lossy().into_owned();
            let (is_dir_nf, is_file_nf, is_sym) = match ent.file_type() {
                Ok(ft) => (ft.is_dir(), ft.is_file(), ft.is_symlink()),
                Err(_) => (false, false, false),
            };
            let is_dir_follow = if is_sym {
                std::fs::metadata(&p).map(|m| m.is_dir()).unwrap_or(false)
            } else {
                is_dir_nf
            };
            out.push(Entry {
                name,
                path: p,
                is_dir_nofollow: is_dir_nf,
                is_file_nofollow: is_file_nf,
                is_symlink: is_sym,
                is_dir_follow,
            });
        }
        Ok(out)
    }

    #[cfg(unix)]
    fn stat(&self, path: &Path, follow: bool) -> Option<StatInfo> {
        use std::os::unix::fs::MetadataExt;
        let md = if follow {
            std::fs::metadata(path)
        } else {
            std::fs::symlink_metadata(path)
        }
        .ok()?;
        Some(StatInfo {
            size: md.size(),
            // CPython の st_mtime と同じ計算（sec + 1e-9 * nsec）
            mtime: md.mtime() as f64 + 1e-9 * md.mtime_nsec() as f64,
            ctime: md.ctime() as f64 + 1e-9 * md.ctime_nsec() as f64,
            mode: md.mode(),
            uid: md.uid(),
            gid: md.gid(),
        })
    }

    #[cfg(windows)]
    fn stat(&self, path: &Path, follow: bool) -> Option<StatInfo> {
        use std::os::windows::fs::MetadataExt;
        let md = if follow {
            std::fs::metadata(path)
        } else {
            std::fs::symlink_metadata(path)
        }
        .ok()?;
        // CPython の attributes_to_mode 相当の簡易版
        let attrs = md.file_attributes();
        let readonly = attrs & 0x1 != 0;
        let is_link = md.file_type().is_symlink();
        let is_dir_attr = attrs & 0x10 != 0; // FILE_ATTRIBUTE_DIRECTORY（ディレクトリ symlink も立つ）
        let mut mode: u32 = if is_link {
            0o120000
        } else if md.is_dir() {
            0o040000
        } else {
            0o100000
        };
        if is_dir_attr {
            mode |= 0o111; // CPython: ディレクトリ（とディレクトリ symlink）は実行ビット付与
        }
        mode |= if readonly { 0o444 } else { 0o666 };
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if matches!(ext.as_deref(), Some("bat" | "cmd" | "exe" | "com")) {
            mode |= 0o111;
        }
        Some(StatInfo {
            size: md.file_size(),
            mtime: md.modified().map(systime_to_f64).unwrap_or(0.0),
            // Windows の st_ctime は作成時刻（CPython 互換）
            ctime: md.created().map(systime_to_f64).unwrap_or(0.0),
            mode,
            uid: 0,
            gid: 0,
        })
    }

    fn read_prefix(&self, path: &Path, limit: usize) -> Option<Vec<u8>> {
        // FIFO は open(O_RDONLY) が書き手が現れるまでブロックする（ソケット・
        // デバイスも read が返らないことがある）ため、通常ファイル以外は
        // 開かずに None（読めないファイルと同じ扱い）にする。
        if !std::fs::metadata(path).ok()?.is_file() {
            return None;
        }
        let f = std::fs::File::open(path).ok()?;
        let mut buf = Vec::new();
        let mut handle = f.take(limit as u64);
        handle.read_to_end(&mut buf).ok()?;
        Some(buf)
    }

    fn read_link(&self, path: &Path) -> Option<String> {
        std::fs::read_link(path)
            .ok()
            .map(|t| t.to_string_lossy().into_owned())
    }

    fn real_path(&self, path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn resolve(&self, path: &str) -> Option<PathBuf> {
        let p = Path::new(path);
        if let Ok(c) = std::fs::canonicalize(p) {
            return Some(c);
        }
        // 存在しないパス: Python の Path.resolve(strict=False) 同様、
        // 絶対化＋字句的正規化のみ行う（cwd が取れない場合は None）。
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::env::current_dir().ok()?.join(p)
        };
        let mut out = PathBuf::new();
        for comp in abs.components() {
            match comp {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                other => out.push(other.as_os_str()),
            }
        }
        Some(out)
    }

    fn now(&self) -> f64 {
        systime_to_f64(std::time::SystemTime::now())
    }

    #[cfg(unix)]
    fn user_name(&self, uid: u32) -> Option<String> {
        unsafe {
            let mut pwd: libc::passwd = std::mem::zeroed();
            let mut buf = [0i8; 4096];
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            let rc = libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr() as *mut _, buf.len(), &mut result);
            if rc == 0 && !result.is_null() {
                let cstr = std::ffi::CStr::from_ptr(pwd.pw_name);
                return Some(cstr.to_string_lossy().into_owned());
            }
            None
        }
    }

    #[cfg(windows)]
    fn user_name(&self, _uid: u32) -> Option<String> {
        None
    }

    #[cfg(unix)]
    fn group_name(&self, gid: u32) -> Option<String> {
        unsafe {
            let mut grp: libc::group = std::mem::zeroed();
            let mut buf = [0i8; 4096];
            let mut result: *mut libc::group = std::ptr::null_mut();
            let rc = libc::getgrgid_r(gid, &mut grp, buf.as_mut_ptr() as *mut _, buf.len(), &mut result);
            if rc == 0 && !result.is_null() {
                let cstr = std::ffi::CStr::from_ptr(grp.gr_name);
                return Some(cstr.to_string_lossy().into_owned());
            }
            None
        }
    }

    #[cfg(windows)]
    fn group_name(&self, _gid: u32) -> Option<String> {
        None
    }
}

// ─── git ─────────────────────────────────────────────────────

pub struct StdGit;

const GIT_TIMEOUT: Duration = Duration::from_secs(8);

/// タイムアウトつきでコマンドを実行し (終了ステータス, stdout) を返す。
/// input があれば stdin へ書き込む。git が固まった場合（fsmonitor フック・
/// ネットワーク FS 等）に dirlens 全体がハングしないよう、全 git 呼び出しは
/// 必ずこの関数を通すこと。パイプ詰まりを避けるため stdout / stdin は
/// 別スレッドで処理する。
fn run_with_timeout(
    mut cmd: Command,
    timeout: Duration,
    input: Option<Vec<u8>>,
) -> Option<(std::process::ExitStatus, Vec<u8>)> {
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child = cmd.spawn().ok()?;
    let writer = input.and_then(|data| {
        let mut stdin = child.stdin.take()?;
        Some(std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&data);
            // drop で stdin を閉じる
        }))
    });
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if let Some(w) = writer {
        let _ = w.join();
    }
    let buf = reader.join().ok()?;
    Some((status, buf))
}

/// PATH からコマンドを探す（--check の存在確認用）。
pub fn has_cmd(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let p = dir.join(name);
        #[cfg(windows)]
        let p_exe = dir.join(format!("{}.exe", name));
        #[cfg(windows)]
        return p.is_file() || p_exe.is_file();
        #[cfg(not(windows))]
        p.is_file()
    })
}

impl GitProvider for StdGit {
    fn log_output(&self, root: &Path, max_commits: usize) -> Option<String> {
        let mut cmd = Command::new("git");
        // --name-only のパスは既定（core.quotePath=true）だと非 ASCII 文字が
        // "\346\227\245.txt" のように 8 進エスケープ付きでクォートされ、
        // 日本語等のファイル名がツリーのパスと一致せず -H の注釈が消える。
        // quotePath を切って生の UTF-8 で受け取る（`"` や制御文字を含む名前は
        // それでもクォートされるため、解析側 parse_git_log で C 形式を復元する）。
        cmd.args([
            "-c",
            "core.quotePath=false",
            "-C",
            &root.to_string_lossy(),
            "log",
            "-n",
            &max_commits.to_string(),
            "--name-only",
            "--date=relative",
            "--pretty=format:\u{1}%H\u{2}%ad\u{2}%an\u{2}%s\u{3}",
        ]);
        let (status, out) = run_with_timeout(cmd, GIT_TIMEOUT, None)?;
        if !status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    fn check_ignore(&self, root: &Path, rel_paths: &[String]) -> Option<Vec<String>> {
        if rel_paths.is_empty() {
            return Some(Vec::new());
        }
        let mut cmd = Command::new("git");
        cmd.args(["-C", &root.to_string_lossy(), "check-ignore", "--stdin", "-z"]);
        let input: Vec<u8> = rel_paths
            .iter()
            .flat_map(|p| p.as_bytes().iter().copied().chain(std::iter::once(0u8)))
            .collect();
        let (status, out) = run_with_timeout(cmd, GIT_TIMEOUT, Some(input))?;
        // check-ignore: 0=無視あり, 1=無視なし, 128=エラー（非リポジトリ等）
        match status.code() {
            Some(0) | Some(1) => {}
            _ => return None,
        }
        let text = String::from_utf8_lossy(&out);
        Some(
            text.split('\0')
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect(),
        )
    }

    fn repo_prefix(&self, root: &Path) -> Option<String> {
        let mut cmd = Command::new("git");
        cmd.args(["-C", &root.to_string_lossy(), "rev-parse", "--show-prefix"]);
        let (status, out) = run_with_timeout(cmd, GIT_TIMEOUT, None)?;
        if !status.success() {
            return None;
        }
        // git は Windows でもスラッシュ区切りで出力するが、念のため統一する
        Some(String::from_utf8_lossy(&out).trim().replace('\\', "/"))
    }

    fn status_output(&self, root: &Path) -> Option<String> {
        let mut cmd = Command::new("git");
        // --untracked-files=all: 既定（normal）だと未追跡ファイルしか無いディレクトリは
        // "?? newdir/" の 1 行に集約され、中のファイルが --status のマークにも
        // --since の変更集合にも載らない（新規ディレクトリのファイルが --since から
        // 丸ごと消える）。ファイル単位で列挙させる。
        cmd.args([
            "-C",
            &root.to_string_lossy(),
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
        ]);
        let (status, out) = run_with_timeout(cmd, GIT_TIMEOUT, None)?;
        if !status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    fn diff_names(&self, root: &Path, ref_: &str) -> Option<String> {
        // ref はユーザー入力。オプション扱いされないよう先頭 "-" を拒否する。
        // ref の後ろに "--" を置き、ref を必ずリビジョンとして解釈させる。
        // これが無いと、ref として不正だが同名のファイルが存在する値
        // （例: `--since README.md`）を git がパス指定と解釈し、エラーにならずに
        // 「そのファイルの未コミット差分」だけを返してしまう。
        if ref_.starts_with('-') {
            return None;
        }
        let mut cmd = Command::new("git");
        cmd.args([
            "-C",
            &root.to_string_lossy(),
            "diff",
            "--name-status",
            "-z",
            ref_,
            "--",
        ]);
        let (status, out) = run_with_timeout(cmd, GIT_TIMEOUT, None)?;
        if !status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    fn show_file(&self, root: &Path, ref_: &str, rel: &str) -> Option<String> {
        if ref_.starts_with('-') {
            return None;
        }
        let mut cmd = Command::new("git");
        cmd.args([
            "-C",
            &root.to_string_lossy(),
            "show",
            &format!("{}:{}", ref_, rel),
        ]);
        let (status, out) = run_with_timeout(cmd, GIT_TIMEOUT, None)?;
        if !status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    fn available(&self) -> bool {
        has_cmd("git")
    }

    fn is_work_tree(&self, root: &Path) -> bool {
        let mut cmd = Command::new("git");
        cmd.args(["-C", &root.to_string_lossy(), "rev-parse", "--is-inside-work-tree"]);
        match run_with_timeout(cmd, GIT_TIMEOUT, None) {
            Some((status, out)) => {
                status.success() && String::from_utf8_lossy(&out).trim() == "true"
            }
            None => false,
        }
    }
}

// ─── クリップボード ───────────────────────────────────────────

pub struct StdClipboard;

fn pipe_to(cmd: &[&str], input: &[u8]) -> Result<bool, std::io::ErrorKind> {
    let mut c = Command::new(cmd[0]);
    c.args(&cmd[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return Err(e.kind()),
    };
    {
        use std::io::Write;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input);
        }
    }
    match child.wait() {
        Ok(status) => Ok(status.success()),
        Err(_) => Ok(false),
    }
}

impl ClipboardProvider for StdClipboard {
    fn copy(&self, text: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            matches!(pipe_to(&["pbcopy"], text.as_bytes()), Ok(true))
        }
        #[cfg(windows)]
        {
            // Python 版と同じく UTF-16 で clip へ渡す
            let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
            bytes.extend_from_slice(&[0xFF, 0xFE]); // BOM (Python の encode("utf-16") 相当)
            for u in text.encode_utf16() {
                bytes.extend_from_slice(&u.to_le_bytes());
            }
            matches!(pipe_to(&["clip"], &bytes), Ok(true))
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            for cmd in [
                &["wl-copy"][..],
                &["xclip", "-selection", "clipboard"][..],
                &["xsel", "--clipboard", "--input"][..],
            ] {
                match pipe_to(cmd, text.as_bytes()) {
                    Ok(ok) => return ok,
                    Err(std::io::ErrorKind::NotFound) => continue,
                    Err(_) => return false,
                }
            }
            false
        }
    }

    fn available(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            has_cmd("pbcopy")
        }
        #[cfg(windows)]
        {
            has_cmd("clip")
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            has_cmd("wl-copy") || has_cmd("xclip") || has_cmd("xsel")
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use dirlens_core::provider::FsProvider;

    /// FIFO は open がブロックするため、read_prefix が開かずに None を
    /// 返すこと（ハングしないこと）を確認する。
    #[test]
    fn read_prefix_skips_fifo() {
        let dir = std::env::temp_dir().join(format!("dirlens_fifo_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("pipe.py");
        let ok = Command::new("mkfifo").arg(&fifo).status().unwrap().success();
        assert!(ok, "mkfifo failed");
        let regular = dir.join("a.py");
        std::fs::write(&regular, "x = 1\n").unwrap();

        assert_eq!(StdFs.read_prefix(&fifo, 1024), None);
        assert_eq!(StdFs.read_prefix(&regular, 1024).as_deref(), Some(&b"x = 1\n"[..]));

        // stat(follow) の mode は FIFO を通常ファイル（S_IFREG）と区別する。
        // report::nested_manifest_hint 等の「通常ファイルか」判定はこれに依存する
        // （FIFO の go.mod / tsconfig.json を通常ファイルと誤認しない）
        let fifo_mode = StdFs.stat(&fifo, true).unwrap().mode & 0o170000;
        assert_eq!(fifo_mode, 0o010000);
        assert_eq!(StdFs.stat(&regular, true).unwrap().mode & 0o170000, 0o100000);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
