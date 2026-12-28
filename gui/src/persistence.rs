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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewKind { Marked, FalsePositive }
#[derive(Clone, Serialize, Deserialize)]
pub struct Review {
    pub kind: ReviewKind,
    pub root: PathBuf,
    pub folder: Folder,
    pub signature: Option<String>,
    pub engine: String,
    #[serde(default)]
    pub members: Vec<GroupMember>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct GroupMember {pub folder:Folder,pub signature:Option<String>}
impl Review {
    pub fn remap(&mut self,from:&Path,to:&Path){
        self.root=crate::scan::remap_path(&self.root,from,to);
        crate::scan::remap_folder(&mut self.folder,from,to);
        for m in &mut self.members{crate::scan::remap_folder(&mut m.folder,from,to);}
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Cache {
    schema: u32,
    engine: String,
    pub entries: BTreeMap<PathBuf, Marker>,
    #[serde(default)]
    pub false_positives: BTreeMap<PathBuf, String>,
    #[serde(default)]
    pub reviews: BTreeMap<PathBuf, Review>,
    #[serde(default)]
    pub restored: BTreeMap<PathBuf, Review>,
    #[serde(default)]
    pub tracked: BTreeMap<PathBuf, PathBuf>,
}
impl Default for Cache {
    fn default() -> Self { Self { schema: SCHEMA, engine: ENGINE.into(), entries: BTreeMap::new(), false_positives: BTreeMap::new(), reviews:BTreeMap::new(), restored:BTreeMap::new(), tracked:BTreeMap::new() } }
}
impl Cache {
    pub fn load(path: &Path) -> Result<Self, String> {
        let data = match fs::read(path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
        };
        let cache: Self = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        if cache.schema != SCHEMA { Ok(Self::default()) } else if cache.engine != ENGINE {
            Ok(Self { false_positives: cache.false_positives, reviews:cache.reviews, restored:cache.restored, tracked:cache.tracked, ..Self::default() })
        } else { Ok(cache) }
    }
    pub fn remap(&mut self, moves:&[(PathBuf,PathBuf)]) {
        for (from,to) in moves {
            for map in [&mut self.reviews,&mut self.restored] {
                let mut next=BTreeMap::new();
                for (_,mut r) in std::mem::take(map) {
                    r.remap(from,to);
                    next.insert(r.folder.path.clone(),r);
                }
                *map=next;
            }
            self.tracked=std::mem::take(&mut self.tracked).into_iter().map(|(p,root)|(crate::scan::remap_path(&p,from,to),crate::scan::remap_path(&root,from,to))).collect();
            let keys:Vec<_>=self.false_positives.keys().filter(|p|p.starts_with(from)).cloned().collect();
            for key in keys {
                if let Some(sig)=self.false_positives.remove(&key) {
                    self.false_positives.insert(crate::scan::remap_path(&key,from,to),sig);
                }
            }
            let keys:Vec<_>=self.entries.keys().filter(|p|p.starts_with(from)).cloned().collect();
            for key in keys {
                if let Some(marker)=self.entries.remove(&key) {
                    self.entries.insert(crate::scan::remap_path(&key,from,to),marker);
                }
            }
        }
    }
    pub fn group_marked(&self,p:&Path)->bool{
        self.reviews.values().any(|r|r.kind==ReviewKind::Marked && !r.members.is_empty() && p.starts_with(&r.folder.path))
    }
    pub fn group_false(&self,p:&Path,sig:Option<&String>)->bool{
        self.reviews.values().any(|r|r.kind==ReviewKind::FalsePositive && r.members.iter().any(|m|m.folder.path==p && m.signature.as_ref().is_some_and(|s|Some(s)==sig)))
    }
    pub fn invalidate_group_member(&mut self,p:&Path){
        self.reviews.retain(|_,r|{
            if r.kind==ReviewKind::FalsePositive && !r.members.is_empty(){
                r.members.retain(|m|m.folder.path!=p);
                !r.members.is_empty()
            }else{true}
        });
    }
    pub fn suppress_confirmed(&self, list:&mut ResultList)->Vec<PathBuf>{
        let root=&list.root;
        let mut suppressed=vec![];
        list.folders.retain(|f|{
            let scope=crate::scan::scope(root,&f.path);
            let exclude=self.group_marked(&f.path) || crate::scan::is_marked(&f.path) || self.reviews.get(&f.path).is_some_and(|r|r.kind==ReviewKind::Marked) ||
                self.reviews.values().any(|r|r.kind==ReviewKind::FalsePositive && r.members.iter().any(|m|m.folder.path==f.path && m.signature.as_ref().is_some_and(|sig|crate::scan::live_signature(scope,&f.path).map_or(true,|live|&live==sig)))) ||
                self.false_positives.get(&f.path).is_some_and(|sig|crate::scan::live_signature(scope,&f.path).map_or(true,|live|&live==sig));
            if exclude{suppressed.push(f.path.clone());}
            !exclude
        });
        suppressed
    }
    pub fn save(&self, path: &Path) -> Result<(), String> { write_json(path, self) }
}
#[derive(Serialize, Deserialize)]
pub struct ResultList {
    schema: u32,
    engine: String,
    pub root: PathBuf,
    pub folders: Vec<Folder>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    external: std::collections::BTreeSet<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history: Option<HistoryMeta>,
}
fn safe_path(p: &Path) -> bool {
    p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}
pub fn is_result_path(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.to_ascii_lowercase().ends_with(".flk.json"))
}
impl ResultList {
    pub fn new(root: PathBuf, folders: Vec<Folder>) -> Self {
        let external=folders.iter().filter(|f|!f.path.starts_with(&root)).map(|f|f.path.clone()).collect();
        Self { schema: SCHEMA, engine: ENGINE.into(), root, folders, external, history: None }
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if !is_result_path(path) { return Err("结果列表文件名须以 .flk.json 结尾".into()); }
        write_json(path, self)
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut list=Self::read_raw(path)?;
        if list.engine != ENGINE {
            for f in &mut list.folders { f.snapshot=None; }
        }
        Ok(list)
    }
    fn read_raw(path: &Path) -> Result<Self, String> {
        if !is_result_path(path) { return Err("请选择 .flk.json 结果列表".into()); }
        let list: Self = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if list.schema != SCHEMA { return Err("不支持的结果列表格式版本".into()); }
        if !safe_path(&list.root) { return Err("结果列表工作目录无效".into()); }
        let mut seen = std::collections::BTreeSet::new();
        for f in &list.folders {
            if !safe_path(&f.path) || (!f.path.starts_with(&list.root) && (!list.external.contains(&f.path) || f.path.parent().is_none())) || !seen.insert(f.path.clone())
                || !f.matches || f.checked > f.rows.len() || f.fake > f.checked
                || f.rows.iter().any(|r| !safe_path(&r.path) || r.path.parent() != Some(f.path.as_path())) {
                return Err("结果列表包含无效或重复的目录/文件".into());
            }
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
#[derive(Clone, Debug, Serialize, Deserialize)]
struct HistoryMeta {
    name: String,
    note: String,
    saved_at: String,
    sort_key: i64,
}
#[derive(Clone, Debug)]
pub struct HistoryRow {
    pub path: PathBuf,
    pub name: String,
    pub note: String,
    pub saved_at: String,
    pub count: usize,
    pub root: PathBuf,
    sort_key: i64,
}
pub struct HistoryCatalog {
    pub rows: Vec<HistoryRow>,
    pub errors: Vec<String>,
}
pub fn history_dir() -> PathBuf { beside_exe("FLK.history") }
fn history_meta(path: &Path) -> HistoryMeta {
    // Legacy result lists copied into the managed directory are also readable.
    let time: chrono::DateTime<chrono::Local> = fs::metadata(path).and_then(|m|m.modified())
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH).into();
    HistoryMeta {
        name: path.file_name().and_then(|n|n.to_str()).unwrap_or("历史分析").trim_end_matches(".flk.json").to_owned(),
        note: String::new(), saved_at:time.format("%Y-%m-%d %H:%M:%S").to_string(),
        sort_key:time.timestamp_millis(),
    }
}
fn managed_file(dir: &Path, path: &Path) -> Result<(), String> {
    if path.parent() != Some(dir) || !is_result_path(path) {return Err("不是历史分析列表文件".into());}
    let meta=fs::symlink_metadata(path).map_err(|e|e.to_string())?;
    if !meta.is_file() || meta.file_type().is_symlink() {return Err("不允许操作非普通历史文件".into());}
    #[cfg(windows)] {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {return Err("不允许操作重解析点历史文件".into());}
    }
    Ok(())
}
pub fn history_catalog(dir: &Path) -> Result<HistoryCatalog, String> {
    let entries=match fs::read_dir(dir) {
        Ok(v)=>v,
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(HistoryCatalog{rows:vec![],errors:vec![]}),
        Err(e)=>return Err(e.to_string()),
    };
    let mut rows=vec![];
    let mut errors=vec![];
    for entry in entries {
        let path=match entry {Ok(e)=>e.path(),Err(e)=>{errors.push(e.to_string());continue;}};
        if !is_result_path(&path) {continue;}
        match managed_file(dir,&path).and_then(|_|ResultList::read_raw(&path)) {
            Ok(list)=>{
                let meta=list.history.unwrap_or_else(||history_meta(&path));
                rows.push(HistoryRow{path,name:meta.name,note:meta.note,saved_at:meta.saved_at,sort_key:meta.sort_key,count:list.folders.len(),root:list.root});
            }
            Err(e)=>errors.push(format!("{}: {e}",path.display())),
        }
    }
    rows.sort_by(|a,b| b.sort_key.cmp(&a.sort_key).then_with(||a.path.cmp(&b.path)));
    Ok(HistoryCatalog{rows,errors})
}
pub fn save_history(dir:&Path,mut list:ResultList)->Result<PathBuf,String>{
    fs::create_dir_all(dir).map_err(|e|e.to_string())?;
    let now=chrono::Local::now();
    let base=now.format("%Y-%m-%d_%H-%M-%S").to_string();
    // Reserve a new filename even when two instances save in the same second.
    let mut name=base.clone();
    let path=loop {
        let path=dir.join(format!("{name}.flk.json"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file)=>{drop(file);break path;},
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{
                name=format!("{base}-{}-{}",std::process::id(),TEMP_ID.fetch_add(1,Ordering::Relaxed));
            }
            Err(e)=>return Err(e.to_string()),
        }
    };
    list.history=Some(HistoryMeta{name,note:String::new(),saved_at:now.format("%Y-%m-%d %H:%M:%S").to_string(),sort_key:now.timestamp_millis()});
    if let Err(e)=list.save(&path){let _=fs::remove_file(&path);return Err(e);}
    Ok(path)
}
pub fn load_history(dir:&Path,path:&Path)->Result<ResultList,String>{
    managed_file(dir,path)?;
    ResultList::load(path)
}
pub fn edit_history(dir:&Path,path:&Path,name:&str,note:&str)->Result<(),String>{
    managed_file(dir,path)?;
    if name.trim().is_empty(){return Err("列表名称不能为空".into());}
    let mut list=ResultList::read_raw(path)?;
    let mut meta=list.history.take().unwrap_or_else(||history_meta(path));
    meta.name=name.trim().to_owned();
    meta.note=note.to_owned();
    list.history=Some(meta);
    // Keep the original result payload and saved time; change only the visible name/note.
    list.save(path)
}
// Rewrite only path references in managed history; keep original results, dates and notes.
pub fn remap_history(dir:&Path,moves:&[(PathBuf,PathBuf)]) -> Vec<String> {
    if moves.is_empty(){return vec![];}
    let entries=match fs::read_dir(dir) {
        Ok(v)=>v,
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return vec![],
        Err(e)=>return vec![format!("读取历史列表失败: {e}")],
    };
    let mut errors=vec![];
    for entry in entries {
        let path=match entry {Ok(e)=>e.path(),Err(e)=>{errors.push(e.to_string());continue;}};
        if !is_result_path(&path){continue;}
        let result=(||->Result<(),String>{
            managed_file(dir,&path)?;
            let mut list=ResultList::read_raw(&path)?;
            let mut changed=false;
            for (from,to) in moves {
                let root=crate::scan::remap_path(&list.root,from,to);
                if root!=list.root {list.root=root;changed=true;}
                for f in &mut list.folders {changed |= crate::scan::remap_folder(f,from,to);}
            }
            if changed {
                list.external=list.folders.iter().filter(|f|!f.path.starts_with(&list.root)).map(|f|f.path.clone()).collect();
                let unique:std::collections::BTreeSet<_>=list.folders.iter().map(|f|&f.path).collect();
                if unique.len()!=list.folders.len(){return Err("历史路径冲突，原记录未覆盖".into());}
                list.save(&path)?;
            }
            Ok(())
        })();
        if let Err(e)=result{errors.push(format!("更新历史列表 {}: {e}",path.display()));}
    }
    errors
}
pub fn delete_history(dir:&Path,path:&Path)->Result<(),String>{
    managed_file(dir,path)?;
    ResultList::read_raw(path)?;
    trash::delete(path).map_err(|e|format!("列表移入回收站失败: {e}"))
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
    fn managed_history_roundtrip_edit_and_legacy() {
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().canonicalize().unwrap();
        let dir=root.join("history");
        let a=save_history(&dir,ResultList::new(root.clone(),vec![])).unwrap();
        let b=save_history(&dir,ResultList::new(root.clone(),vec![])).unwrap();
        assert_ne!(a,b);
        let catalog=history_catalog(&dir).unwrap();
        assert_eq!(catalog.rows.len(),2);
        let before=catalog.rows.iter().find(|r|r.path==a).unwrap();
        assert!(!before.saved_at.is_empty());
        let date=before.saved_at.clone();
        edit_history(&dir,&a,"专辑初筛","待 Spek 检查").unwrap();
        let catalog=history_catalog(&dir).unwrap();
        let after=catalog.rows.iter().find(|r|r.path==a).unwrap();
        assert_eq!((&*after.name,&*after.note,&*after.saved_at),("专辑初筛","待 Spek 检查",date.as_str()));
        assert_eq!(load_history(&dir,&a).unwrap().root,root);
        assert!(edit_history(&dir,&a," ","").is_err());
        // Older manually saved lists still appear when copied into the history folder.
        let legacy=dir.join("old.flk.json");
        ResultList::new(root.clone(),vec![]).save(&legacy).unwrap();
        assert_eq!(history_catalog(&dir).unwrap().rows.len(),3);
        let outside=root.join("outside.flk.json");
        ResultList::new(root,vec![]).save(&outside).unwrap();
        assert!(delete_history(&dir,&outside).is_err());
        assert!(outside.exists());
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
