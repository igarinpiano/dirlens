//! 永続キャッシュ（CacheProvider の std 実装）。
//!
//! 置き場所: `$XDG_CACHE_HOME/dirlens/`（無ければ `~/.cache/dirlens/`）に
//! ルートパスのハッシュごとに 1 ファイル（JSON）。トークン計数（BPE）の
//! 再実行を省くのが目的で、キーに size / mtime を含むため明示的な無効化は不要。
//! `--no-cache` / `DIRLENS_CACHE=off` / compat モードでは使われない。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dirlens_core::provider::CacheProvider;

fn fnv1a64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn cache_dir() -> Option<PathBuf> {
    if let Some(x) = std::env::var_os("XDG_CACHE_HOME") {
        if !x.is_empty() {
            return Some(PathBuf::from(x).join("dirlens"));
        }
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(".cache").join("dirlens"))
}

/// `--clear-cache`: 永続トークンキャッシュ（プロジェクトごとに `tokens-<hash>.json`
/// 1 ファイル）を全て削除する。ディレクトリが無ければ 0 件として成功扱い。
pub fn clear_all() -> std::io::Result<usize> {
    let Some(dir) = cache_dir() else {
        return Ok(0);
    };
    clear_dir(&dir)
}

/// `clear_all` の本体。指定ディレクトリ内の `tokens-*.json` だけを削除する
/// （キャッシュディレクトリ自体は dirlens 専用だが、将来ここへ別種のファイルが
/// 増えても壊さないよう命名パターンで絞る）。ディレクトリが無ければ 0 件。
/// 実ディレクトリ（$XDG_CACHE_HOME 等）に依存せずテストできるよう分離してある。
fn clear_dir(dir: &Path) -> std::io::Result<usize> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0usize;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // 中断されたプロセスが残した flush の一時ファイル（*.json.tmp.*）も掃除する
        if name.starts_with("tokens-") && (name.ends_with(".json") || name.contains(".json.tmp")) {
            std::fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// flush 用の一時ファイル名（`tokens-<hash>.json.tmp.<pid>.<nanos>`）。
fn tmp_path(p: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let mut name = p.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp.{}.{}", std::process::id(), nanos));
    p.with_file_name(name)
}

/// エントリ数の上限（超えたら古い集合ごと捨てて作り直す）。
const MAX_ENTRIES: usize = 200_000;

pub struct StdCache {
    path: Option<PathBuf>,
    state: Mutex<CacheState>,
}

struct CacheState {
    map: HashMap<String, String>,
    loaded: bool,
    dirty: bool,
    /// この実行で put したキー（flush 時に同じファイルの古い版のエントリを捨てる）
    put_keys: HashSet<String>,
}

/// トークンキャッシュのキー `tok:<rel>:<size>:<mtime_ns>:<方式>:<読み込み上限>` から
/// 「同じファイル・同じ計数条件」を表すグループ（size / mtime を除いた部分）を返す。
/// rel 自体に ':' が含まれうるため右から分割する。形式外のキーは None。
fn cache_group(key: &str) -> Option<String> {
    let mut it = key.rsplitn(5, ':');
    let limit = it.next()?;
    let mode = it.next()?;
    let _mtime = it.next()?;
    let _size = it.next()?;
    let head = it.next()?;
    head.starts_with("tok:")
        .then(|| format!("{}\0{}\0{}", head, mode, limit))
}

/// 今回 put したキーと同じグループに属する、それ以外（＝ファイル変更前の古い
/// size / mtime の版）のエントリを取り除く。キーに size / mtime を含むため
/// 古い版は二度とヒットせず、放置するとファイルを編集するたびにキャッシュが
/// 単調に肥大化していた（上限 MAX_ENTRIES に達すると全消去される崖もあった）。
fn prune_superseded(map: &mut HashMap<String, String>, put_keys: &HashSet<String>) {
    if put_keys.is_empty() {
        return;
    }
    let groups: HashSet<String> = put_keys.iter().filter_map(|k| cache_group(k)).collect();
    if groups.is_empty() {
        return;
    }
    map.retain(|k, _| {
        put_keys.contains(k) || cache_group(k).is_none_or(|g| !groups.contains(&g))
    });
}

impl StdCache {
    pub fn new(root: &Path) -> StdCache {
        let path = cache_dir().map(|d| {
            d.join(format!(
                "tokens-{:016x}.json",
                fnv1a64(root.to_string_lossy().as_bytes())
            ))
        });
        StdCache {
            path,
            state: Mutex::new(CacheState {
                map: HashMap::new(),
                loaded: false,
                dirty: false,
                put_keys: HashSet::new(),
            }),
        }
    }

    fn ensure_loaded(&self, st: &mut CacheState) {
        if st.loaded {
            return;
        }
        st.loaded = true;
        let Some(p) = &self.path else { return };
        if let Ok(text) = std::fs::read_to_string(p) {
            if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&text) {
                st.map = map;
            }
        }
    }

    /// 変更があればディスクへ書き戻す（main の最後に一度呼ぶ）。
    pub fn flush(&self) {
        let mut st = self.state.lock().unwrap();
        if !st.dirty {
            return;
        }
        let st = &mut *st;
        prune_superseded(&mut st.map, &st.put_keys);
        let Some(p) = &self.path else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string(&st.map) {
            // 一時ファイル名はプロセスごとに一意にする（固定名だと同じルートを
            // 並列に走らせた複数プロセスが同じ tmp に書き込み合い、壊れた JSON が
            // rename されてキャッシュ全損になりうる）。rename は同一ディレクトリ内で
            // アトミックなので、読み手は常に完全な旧版か新版のどちらかを見る
            // （同時書き込みは最後の rename が勝つだけ）。
            let tmp = tmp_path(p);
            if std::fs::write(&tmp, json).is_ok() {
                if std::fs::rename(&tmp, p).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
}

impl CacheProvider for StdCache {
    fn get(&self, key: &str) -> Option<String> {
        let mut st = self.state.lock().unwrap();
        self.ensure_loaded(&mut st);
        st.map.get(key).cloned()
    }

    fn put(&self, key: &str, value: String) {
        let mut st = self.state.lock().unwrap();
        self.ensure_loaded(&mut st);
        if st.map.len() >= MAX_ENTRIES {
            st.map.clear();
        }
        st.map.insert(key.to_string(), value);
        st.put_keys.insert(key.to_string());
        st.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_dir_removes_only_token_cache_files() {
        let dir = std::env::temp_dir().join(format!(
            "dirlens_clear_cache_test_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tokens-abc123.json"), "{}").unwrap();
        std::fs::write(dir.join("tokens-def456.json"), "{}").unwrap();
        std::fs::write(dir.join("not-a-cache-file.txt"), "keep me").unwrap();

        let removed = clear_dir(&dir).unwrap();
        assert_eq!(removed, 2);
        assert!(!dir.join("tokens-abc123.json").exists());
        assert!(!dir.join("tokens-def456.json").exists());
        assert!(dir.join("not-a-cache-file.txt").exists());

        // 2回目は0件（既に消えている）で、存在しないファイルの再削除でエラーにならない。
        assert_eq!(clear_dir(&dir).unwrap(), 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flush_tmp_names_are_unique_and_cleaned_by_clear() {
        let p = PathBuf::from("/x/tokens-0123.json");
        let a = tmp_path(&p);
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("tokens-0123.json.tmp."), "{}", name);
        assert!(name.contains(&std::process::id().to_string()));
        assert_eq!(a.parent(), p.parent());

        let dir = std::env::temp_dir().join(format!(
            "dirlens_clear_tmp_test_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tokens-abc.json.tmp.123.456"), "{").unwrap();
        assert_eq!(clear_dir(&dir).unwrap(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn concurrent_flushes_never_leave_corrupt_json() {
        // 同じキャッシュファイルへ複数スレッド（＝並列プロセス相当）が同時に flush
        // しても、最終的なファイルは常に完全な JSON で、tmp も残らない。
        let dir = std::env::temp_dir().join(format!(
            "dirlens_flush_race_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tokens-race.json");
        std::thread::scope(|scope| {
            for t in 0..8 {
                let path = path.clone();
                scope.spawn(move || {
                    for i in 0..20 {
                        let c = StdCache {
                            path: Some(path.clone()),
                            state: Mutex::new(CacheState {
                                map: HashMap::new(),
                                loaded: true,
                                dirty: false,
                                put_keys: HashSet::new(),
                            }),
                        };
                        c.put(&format!("k{}-{}", t, i), "x".repeat(4096));
                        c.flush();
                    }
                });
            }
        });
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(serde_json::from_str::<HashMap<String, String>>(&text).is_ok());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flush_prunes_superseded_versions_of_the_same_file() {
        let mut map: HashMap<String, String> = HashMap::new();
        // 古い版（size/mtime 違い）・別ファイル・別方式（chr）・rel に ':' を含む名前
        map.insert("tok:src/a.rs:10:100:bpe:5000000".into(), "1,1".into());
        map.insert("tok:src/a.rs:12:200:bpe:5000000".into(), "2,2".into());
        map.insert("tok:src/a.rs:10:100:chr:5000000".into(), "3,3".into());
        map.insert("tok:src/b.rs:10:100:bpe:5000000".into(), "4,4".into());
        map.insert("tok:x:y.rs:1:1:bpe:5000000".into(), "5,5".into());
        map.insert("tok:x:y.rs:2:2:bpe:5000000".into(), "6,6".into());
        map.insert("unrelated".into(), "7".into());
        let put: HashSet<String> = [
            "tok:src/a.rs:12:200:bpe:5000000".to_string(),
            "tok:x:y.rs:2:2:bpe:5000000".to_string(),
        ]
        .into_iter()
        .collect();
        prune_superseded(&mut map, &put);
        assert!(!map.contains_key("tok:src/a.rs:10:100:bpe:5000000"));
        assert!(map.contains_key("tok:src/a.rs:12:200:bpe:5000000"));
        assert!(map.contains_key("tok:src/a.rs:10:100:chr:5000000"));
        assert!(map.contains_key("tok:src/b.rs:10:100:bpe:5000000"));
        assert!(!map.contains_key("tok:x:y.rs:1:1:bpe:5000000"));
        assert!(map.contains_key("tok:x:y.rs:2:2:bpe:5000000"));
        assert!(map.contains_key("unrelated"));
    }

    #[test]
    fn clear_dir_missing_directory_is_zero_not_error() {
        let dir = std::env::temp_dir().join(format!(
            "dirlens_clear_cache_missing_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        assert!(!dir.exists());
        assert_eq!(clear_dir(&dir).unwrap(), 0);
    }
}
