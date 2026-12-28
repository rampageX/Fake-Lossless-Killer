use crate::scan::{Folder, Options};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs::{self, OpenOptions}, io::Write, path::{Component, Path, PathBuf}, sync::atomic::{AtomicU64, Ordering}};
const SCHEMA: u32 = 1;
pub const ENGINE: &str = env!("FLK_ENGINE_ID");
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

pub fn beside_exe(name: &str) -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}
fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut temp;
    let mut file;
    loop {
        temp = parent.join(format!(".flk-save-{}-{}.tmp", std::process::id(), TEMP_ID.fetch_add(1, Ordering::Relaxed)));
        match OpenOptions::new().create_new(true).write(true).open(&temp) {
            Ok(f) => { file = f; break; }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    let write = file.write_all(&data).and_then(|_| file.sync_all());
    drop(file);
    let result = write.and_then(|_| fs::rename(&temp, path));
    if result.is_err() { let _ = fs::remove_file(temp); }
    result.map_err(|e| e.to_string())
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    quick: bool, samples: usize, threshold: u32, narrowed: bool, upsampled: bool,
}
impl From<Options> for Rule {
    fn from(o: Options) -> Self {
        Self { quick: o.quick, samples: if o.quick { o.samples } else { 0 },
            threshold: if o.quick { 0 } else { o.threshold },
            narrowed: o.narrowed, upsampled: o.upsampled }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Marker {
    pub signature: String,
    pub rule: Rule,
    pub matched: bool,
}
#[derive(Serialize, Deserialize)]
pub struct Cache {
    schema: u32,
    engine: String,
    pub entries: BTreeMap<PathBuf, Marker>,
}
impl Default for Cache {
    fn default() -> Self { Self { schema: SCHEMA, engine: ENGINE.into(), entries: BTreeMap::new() } }
}
impl Cache {
    pub fn load(path: &Path) -> Result<Self, String> {
        let data = match fs::read(path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
        };
        let cache: Self = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        if cache.schema != SCHEMA || cache.engine != ENGINE { Ok(Self::default()) } else { Ok(cache) }
    }
    pub fn save(&self, path: &Path) -> Result<(), String> { write_json(path, self) }
}
#[derive(Serialize, Deserialize)]
pub struct ResultList {
    schema: u32,
    engine: String,
    pub root: PathBuf,
    pub folders: Vec<Folder>,
}
fn safe_path(p: &Path) -> bool {
    p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}
pub fn is_result_path(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.to_ascii_lowercase().ends_with(".flk.json"))
}
impl ResultList {
    pub fn new(root: PathBuf, folders: Vec<Folder>) -> Self {
        Self { schema: SCHEMA, engine: ENGINE.into(), root, folders }
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if !is_result_path(path) { return Err("结果列表文件名须以 .flk.json 结尾".into()); }
        write_json(path, self)
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        if !is_result_path(path) { return Err("请选择 .flk.json 结果列表".into()); }
        let mut list: Self = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if list.schema != SCHEMA { return Err("不支持的结果列表格式版本".into()); }
        if !safe_path(&list.root) { return Err("结果列表工作目录无效".into()); }
        let mut seen = std::collections::BTreeSet::new();
        for f in &mut list.folders {
            if !safe_path(&f.path) || !f.path.starts_with(&list.root) || !seen.insert(f.path.clone())
                || !f.matches || f.checked > f.rows.len() || f.fake > f.checked
                || f.rows.iter().any(|r| !safe_path(&r.path) || r.path.parent() != Some(f.path.as_path())) {
                return Err("结果列表包含无效或重复的目录/文件".into());
            }
            // Old engine reports remain reviewable, but cannot authorize a filesystem deletion.
            if list.engine != ENGINE { f.snapshot = None; }
        }
        Ok(list)
    }
}
pub fn merge_results(current: &mut BTreeMap<PathBuf, Folder>, incoming: Vec<Folder>) {
    for f in incoming {
        match current.entry(f.path.clone()) {
            std::collections::btree_map::Entry::Vacant(e) => { e.insert(f); }
            std::collections::btree_map::Entry::Occupied(mut e) => {
                // Do not downgrade a current complete scan or mix rows from different snapshots.
                if (e.get().snapshot.is_none() && f.snapshot.is_some())
                    || (e.get().quick && !f.quick && f.snapshot.is_some() && f.snapshot == e.get().snapshot) {
                    e.insert(f);
                }
            }
        }
    }
}
pub fn delete_list(path: &Path) -> Result<(), String> {
    ResultList::load(path)?;
    trash::delete(path).map_err(|e| format!("列表移入回收站失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn atomic_cache_roundtrip_and_engine_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let mut c = Cache::default();
        let opts = Options { quick: true, samples: 1, threshold: 80, narrowed: false, upsampled: false, jobs: 1 };
        c.entries.insert(dir.path().join("album"), Marker { signature: "abc".into(), rule: opts.into(), matched: true });
        c.save(&path).unwrap();
        assert_eq!(Cache::load(&path).unwrap().entries.len(), 1);
        c.engine = "old".into();
        c.save(&path).unwrap();
        assert!(Cache::load(&path).unwrap().entries.is_empty());
    }
    #[test]
    fn list_roundtrip_and_invalid_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("test.flk.json");
        ResultList::new(root.clone(), vec![]).save(&path).unwrap();
        assert_eq!(ResultList::load(&path).unwrap().root, root);
        assert!(ResultList::new(PathBuf::from("relative"), vec![]).save(&path).is_ok());
        assert!(ResultList::load(&path).is_err());
    }
}
