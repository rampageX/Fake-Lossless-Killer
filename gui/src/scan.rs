use lossless_checker::{Finding, Inspection};
use crate::persistence::{Cache, HistoryCatalog, Marker, ResultList, Rule, Review, ReviewKind, ENGINE};
use serde::{Deserialize, Serialize};
use rayon::prelude::*;
use std::{collections::BTreeSet, fs, path::{Path, PathBuf}, sync::{atomic::{AtomicBool, Ordering}, mpsc::Sender, Mutex}, time::{Duration, Instant, SystemTime}};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Options {
    pub quick: bool,
    pub samples: usize,
    pub threshold: u32,
    pub narrowed: bool,
    pub upsampled: bool,
    pub jobs: usize,
}
impl Options {
    pub fn fake(self, f: Finding) -> bool {
        matches!(f, Finding::Suspect | Finding::DsdSuspicious)
            || self.narrowed && f == Finding::Narrowed
            || self.upsampled && f == Finding::Upsampled
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    name: std::ffi::OsString,
    len: u64,
    modified: Option<SystemTime>,
    dir: bool,
    link: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Row {
    pub path: PathBuf,
    pub bytes: u64,
    pub inspection: Option<Inspection>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Folder {
    pub path: PathBuf,
    pub rows: Vec<Row>,
    pub snapshot: Option<Vec<Stamp>>,
    pub quick: bool,
    pub fake: usize,
    pub checked: usize,
    pub matches: bool,
    pub options: Options,
}
impl Folder {
    pub fn bytes(&self) -> u64 { self.rows.iter().map(|r| r.bytes).sum() }
    pub fn denominator(&self) -> usize { if self.quick { self.checked } else { self.rows.len() } }
    pub fn ratio(&self) -> f64 { self.fake as f64 * 100.0 / self.denominator().max(1) as f64 }
}
pub enum Event {
    Storage(String, usize),
    Plan { root: PathBuf, dirs: usize, files: usize, cached: usize },
    Cached { path: PathBuf, marker: Marker },
    Cleared(PathBuf),
    ListLoaded { result: Result<ResultList, String>, merge: bool, suppressed: Vec<PathBuf> },
    HistoryUpdated { result: Result<HistoryCatalog, String>, message: String },
    Marked,
    Progress,
    Folder(Folder),
    Done { cancelled: bool, errors: Vec<String> },
    Deleted { removed: Vec<PathBuf>, errors: Vec<String> },
    ParentPlanned { result:Result<crate::review::ParentPlan,String> },
    Moved { moves:Vec<(PathBuf,PathBuf)>, updated:Vec<Folder>, errors:Vec<String> },
    ReviewsLoaded { result: Result<Vec<Review>, String> },
    Reviewed { moves: Vec<(PathBuf,PathBuf)>, removed: Vec<PathBuf>, restored: Vec<Review>, recheck: usize, errors: Vec<String>, reset: bool },
}
pub fn reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() { return true; }
    #[cfg(windows)] {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return true; }
    }
    false
}
fn audio(path: &Path) -> bool {
    matches!(path.extension().and_then(|v| v.to_str()).unwrap_or("").to_ascii_lowercase().as_str(),
        "flac" | "wav" | "m4a" | "aif" | "aiff" | "caf" | "alac" | "dsf" | "dff")
}
pub fn list(dir: &Path) -> std::io::Result<(Vec<Row>, Vec<Stamp>, Vec<PathBuf>)> {
    let mut rows = Vec::new();
    let mut stamps = Vec::new();
    let mut children = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        let link = reparse(&meta);
        let is_dir = meta.is_dir();
        if !link && is_dir && !entry.file_name().to_string_lossy().starts_with(".flk-transfer-") { children.push(path.clone()); }
        if !link && meta.is_file() && audio(&path) {
            rows.push(Row { path, bytes: meta.len(), inspection: None });
        }
        stamps.push(Stamp { name: entry.file_name(), len: meta.len(), modified: meta.modified().ok(), dir: is_dir, link });
    }
    rows.sort_by(|a,b| a.path.cmp(&b.path));
    stamps.sort_by(|a,b| a.name.cmp(&b.name));
    children.sort();
    Ok((rows, stamps, children))
}
pub fn sample_indices(total: usize, n: usize) -> Vec<usize> {
    let k = n.max(1).min(total);
    match k {
        0 => vec![],
        1 => vec![total / 2],
        _ => (0..k).map(|i| ((i as u128 * (total - 1) as u128) / (k - 1) as u128) as usize).collect(),
    }
}
pub fn qualifies(quick: bool, fake: usize, checked: usize, total: usize, threshold: u32) -> bool {
    if checked == 0 || fake == 0 { return false; }
    if quick { fake == checked } else {
        checked == total && (fake as u128 * 100) >= (total as u128 * threshold.clamp(1,100) as u128)
    }
}
// Stable directory-level hash over sorted immediate audio-entry metadata only.
pub fn signature(stamps: &[Stamp]) -> Option<String> {
    let mut hash = 0xcbf29ce484222325u64;
    let mut add = |bytes: &[u8]| {
        for b in bytes { hash = (hash ^ u64::from(*b)).wrapping_mul(0x100000001b3); }
    };
    for stamp in stamps.iter().filter(|s| !s.dir && !s.link && audio(Path::new(&s.name))) {
        let name = stamp.name.as_encoded_bytes();
        add(&(name.len() as u64).to_le_bytes());
        add(name);
        add(&stamp.len.to_le_bytes());
        let time = stamp.modified?;
        let (negative, diff) = match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(d) => (0u8, d), Err(e) => (1u8, e.duration()),
        };
        add(&[negative]);
        add(&diff.as_secs().to_le_bytes());
        add(&diff.subsec_nanos().to_le_bytes());
    }
    Some(format!("{hash:016x}"))
}
// Checkpoint the first completed directory immediately, then at most every five
// seconds. The final checkpoint is unconditional, including on ordinary stop.
struct Checkpoint<'a> {
    cache: Cache,
    path: Option<&'a Path>,
    last: Option<Instant>,
}
impl Checkpoint<'_> {
    fn mark(&mut self, path: PathBuf, marker: Marker) -> Result<(), String> {
        self.cache.entries.insert(path, marker);
        if let Some(path) = self.path {
            if self.last.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
                self.last = Some(Instant::now());
                self.cache.save(path)?;
            }
        }
        Ok(())
    }
    fn finish(self) -> Result<(), String> {
        if let Some(path) = self.path { self.cache.save(path)?; }
        Ok(())
    }
}
pub fn run(root: PathBuf, only: Option<PathBuf>, opts: Options, auto: bool, cancel: &AtomicBool, tx: &Sender<Event>, cache_path: Option<&Path>, bypass: bool) -> Result<Vec<String>, String> {
    run_with_inspector(root, only, opts, auto, cancel, tx, cache_path, bypass, lossless_checker::inspect)
}
fn run_with_inspector<F: Fn(&Path)->Inspection + Sync>(root: PathBuf, only: Option<PathBuf>, mut opts: Options, auto: bool, cancel: &AtomicBool, tx: &Sender<Event>, cache_path: Option<&Path>, bypass: bool, inspect: F) -> Result<Vec<String>, String> {
    let root = fs::canonicalize(root).map_err(|e| format!("工作目录: {e}"))?;
    if !root.is_dir() { return Err("工作目录不是文件夹".into()); }
    let (disk, suggested) = crate::storage::detect(&root);
    if auto { opts.jobs = suggested; }
    opts.jobs = opts.jobs.clamp(1, 32);
    let _ = tx.send(Event::Storage(disk, opts.jobs));
    let mut stack = vec![only.as_ref().unwrap_or(&root).clone()];
    let single = only.is_some();
    let mut plans = Vec::new();
    let mut errors = Vec::new();
    let mut cache = match cache_path.map(Cache::load) {
        Some(Ok(c)) => c,
        Some(Err(e)) => return Err(format!("读取验证缓存失败，为保护人工记录已停止: {e}")),
        None => Cache::default(),
    };
    let mut tracked=cache.tracked.clone();
    // Reviewed false positives outside the work root still belong to that root.
    // For a series, discover new child albums as well as validating known members.
    let external_series:Vec<_>=cache.reviews.values().filter(|r|r.root==root && r.kind==ReviewKind::FalsePositive && !r.members.is_empty() && !r.folder.path.starts_with(&root)).map(|r|r.folder.path.clone()).collect();
    for r in cache.reviews.values().filter(|r|r.root==root && r.kind==ReviewKind::FalsePositive && !r.folder.path.starts_with(&root)){
        tracked.insert(r.folder.path.clone(),root.clone());
    }
    if !single{stack.extend(tracked.iter().filter(|(p,r)|**r==root && !p.starts_with(&root)).map(|(p,_)|p.clone()));}
    let mut visited=BTreeSet::new();
    let rule = Rule::from(opts);
    let mut hits = Vec::new();
    let mut empty = Vec::new();
    let mut restored = Vec::new();
    let mut files = 0;
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) { break; }
        if !visited.insert(dir.clone()){continue;}
        let external_group=external_series.iter().any(|p|dir.starts_with(p));
        if (!dir.starts_with(&root) && tracked.get(&dir)!=Some(&root) && !external_group) || fs::canonicalize(&dir).ok().as_ref() != Some(&dir) {
            errors.push(format!("跳过已移动/重定向目录: {}", dir.display()));
            continue;
        }
        match list(&dir) {
            Ok((rows, stamps, children)) => {
                // Descendants remain independent even when this album is cached.
                if !single && (dir.starts_with(&root)||external_group) { stack.extend(children.into_iter().rev()); }
                let sig = signature(&stamps);
                if cache.group_marked(&dir){
                    empty.push(dir);continue;
                }
                if !bypass && !single && cache.group_false(&dir,sig.as_ref()){
                    empty.push(dir);continue;
                }
                cache.invalidate_group_member(&dir);
                // Explicitly marked albums stay managed even when automatic cache is bypassed.
                if (dir != root && is_marked(&dir)) || cache.reviews.get(&dir).is_some_and(|r|r.kind==ReviewKind::Marked) {
                    cache.false_positives.remove(&dir);
                    cache.restored.remove(&dir);
                    if !cache.reviews.contains_key(&dir) {
                        let folder=Folder{path:dir.clone(),rows,snapshot:None,quick:opts.quick,fake:0,checked:0,matches:true,options:opts};
                        cache.reviews.insert(dir.clone(),Review{kind:ReviewKind::Marked,root:root.clone(),folder,signature:sig,engine:ENGINE.into(),members:vec![]});
                    }
                    empty.push(dir);
                    continue;
                }
                if !rows.is_empty() {
                    if !dir.starts_with(&root){cache.tracked.insert(dir.clone(),root.clone());tracked.insert(dir.clone(),root.clone());}
                    if !bypass && !single && cache.false_positives.get(&dir).is_some_and(|m|Some(m)==sig.as_ref()) {
                        if !cache.reviews.contains_key(&dir) {
                            let folder=Folder{path:dir.clone(),rows,snapshot:None,quick:opts.quick,fake:0,checked:0,matches:true,options:opts};
                            cache.reviews.insert(dir.clone(),Review{kind:ReviewKind::FalsePositive,root:root.clone(),folder,signature:sig.clone(),engine:ENGINE.into(),members:vec![]});
                        }
                        cache.tracked.remove(&dir);
                        hits.push((dir, Marker { signature: sig.unwrap(), rule:rule.clone(), matched:false }));
                        continue;
                    }
                    cache.false_positives.remove(&dir);
                    if cache.reviews.get(&dir).is_some_and(|r|r.members.is_empty()){cache.reviews.remove(&dir);}
                    if !bypass && !single {
                        if let Some(r)=cache.restored.get(&dir).filter(|r|r.engine==ENGINE && r.signature==sig && Rule::from(r.folder.options)==rule) {
                            restored.push(r.folder.clone());
                            continue;
                        }
                        if let Some(marker) = cache.entries.get(&dir).filter(|m| Some(&m.signature) == sig.as_ref() && m.rule == rule) {
                            hits.push((dir, marker.clone()));
                            continue;
                        }
                    }
                    cache.restored.remove(&dir);
                    // A failed, changed or cancelled recheck must not leave a valid old marker.
                    cache.entries.remove(&dir);
                    let indices = if opts.quick { sample_indices(rows.len(), opts.samples) } else { (0..rows.len()).collect() };
                    files += indices.len();
                    plans.push((dir, rows, stamps, indices, sig));
                } else {
                    cache.entries.remove(&dir);
                    cache.false_positives.remove(&dir);
                    if cache.reviews.get(&dir).is_some_and(|r|r.members.is_empty()){cache.reviews.remove(&dir);}
                    cache.restored.remove(&dir);
                    empty.push(dir);
                }
            }
            Err(e) => {
                cache.entries.remove(&dir);
                errors.push(format!("{}: {e}", dir.display()));
            }
        }
    }
    let _ = tx.send(Event::Plan { root:root.clone(), dirs: plans.len(), files, cached: hits.len()+restored.len() });
    for (path, marker) in hits { let _ = tx.send(Event::Cached { path, marker }); }
    for path in empty { let _ = tx.send(Event::Cleared(path)); }
    for folder in restored {let _=tx.send(Event::Folder(folder));}
    let cache = Mutex::new(Checkpoint {cache, path:cache_path, last:None});
    let decode_errors = Mutex::new(Vec::<String>::new());
    let pool = rayon::ThreadPoolBuilder::new().num_threads(opts.jobs).build().map_err(|e| e.to_string())?;
    pool.install(|| {
        plans.into_par_iter().for_each(|(path, mut rows, stamps, indices, sig)| {
            if cancel.load(Ordering::Relaxed) { return; }
            let chosen: BTreeSet<usize> = indices.into_iter().collect();
            rows.par_iter_mut().enumerate().for_each(|(i, row)| {
                if !chosen.contains(&i) || cancel.load(Ordering::Relaxed) { return; }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inspect(&row.path)))
                    .unwrap_or_else(|_| Inspection { finding: Finding::Error, sample_rate: None, cutoff_hz: None, detail: "检测引擎异常".into() });
                if result.finding == Finding::Error {
                    if let Ok(mut log) = decode_errors.lock() {
                        log.push(format!("{}: {}", row.path.display(), result.detail));
                    }
                }
                row.inspection = Some(result);
                let _ = tx.send(Event::Progress);
            });
            let checked = rows.iter().filter(|r| r.inspection.is_some()).count();
            if checked != chosen.len() { return; }
            let fake = rows.iter().filter(|r| r.inspection.as_ref().is_some_and(|v| opts.fake(v.finding))).count();
            let matches = qualifies(opts.quick, fake, checked, rows.len(), opts.threshold);
            let failed = rows.iter().any(|r| r.inspection.as_ref().is_some_and(|i| i.finding == Finding::Error));
            let unchanged = fs::canonicalize(&path).ok().as_ref() == Some(&path)
                && list(&path).is_ok_and(|(_, now, _)| now == stamps);
            if !unchanged {
                if let Ok(mut log) = decode_errors.lock() {
                    log.push(format!("扫描期间目录发生变化，未缓存: {}", path.display()));
                }
            }
            if !failed && unchanged {
                if let Some(signature) = sig {
                    if let Ok(mut c) = cache.lock() {
                        let result=c.mark(path.clone(), Marker { signature, rule: rule.clone(), matched: matches });
                        let _=tx.send(Event::Marked);
                        if let Err(e)=result {
                            if let Ok(mut log)=decode_errors.lock() {
                                let message=format!("保存验证缓存失败: {e}");
                                if !log.contains(&message){log.push(message);}
                            }
                        }
                    }
                }
            }
            if matches || single {
                let snapshot = unchanged.then_some(stamps);
                let f=Folder { path, rows, snapshot, quick: opts.quick, fake, checked, matches, options: opts };
                if tracked.contains_key(&f.path) && !failed && unchanged{
                    if let Ok(mut c)=cache.lock(){
                        if matches{
                            c.cache.restored.insert(f.path.clone(),Review{kind:ReviewKind::Marked,root:root.clone(),folder:f.clone(),signature:f.snapshot.as_ref().and_then(|s|signature(s)),engine:ENGINE.into(),members:vec![]});
                        }else{c.cache.tracked.remove(&f.path);c.cache.restored.remove(&f.path);}
                    }
                }
                let _ = tx.send(Event::Folder(f));
            } else if !failed && unchanged {
                if let Ok(mut c)=cache.lock(){c.cache.tracked.remove(&path);c.cache.restored.remove(&path);}
                let _ = tx.send(Event::Cleared(path));
            }
        });
    });
    errors.extend(decode_errors.into_inner().unwrap_or_default());
    let cache=cache.into_inner().map_err(|_|"验证缓存锁异常".to_owned())?;
    if let Err(e)=cache.finish() {
        let message=format!("保存验证缓存失败: {e}");
        if !errors.contains(&message){errors.push(message);}
    }
    Ok(errors)
}
// Confirm a live direct directory without changing any audio or folder names.
pub fn scope<'a>(root:&'a Path,path:&'a Path)->&'a Path{
    if path.starts_with(root){root}else{path.parent().unwrap_or(path)}
}
pub fn live_signature(root:&Path,path:&Path)->Result<String,String>{
    if !path.starts_with(root) || fs::canonicalize(root).ok().as_deref()!=Some(root)
        || fs::canonicalize(path).ok().as_deref()!=Some(path) {
        return Err("目录不存在、已移动或超出工作范围".into());
    }
    let meta=fs::symlink_metadata(path).map_err(|e|e.to_string())?;
    if !meta.is_dir() || reparse(&meta){return Err("目录不是普通文件夹".into());}
    let (rows,stamps,_)=list(path).map_err(|e|e.to_string())?;
    if rows.is_empty(){return Err("目录没有可识别音频".into());}
    signature(&stamps).ok_or_else(||"无法读取音频修改时间".into())
}
pub fn review_folder(path:&Path,opts:Options)->Folder{
    let rows=list(path).map(|(rows,_,_)|rows).unwrap_or_default();
    Folder{path:path.to_path_buf(),rows,snapshot:None,quick:opts.quick,fake:0,checked:0,matches:true,options:opts}
}
pub fn reset_mark(root:&Path,path:&Path)->Result<PathBuf,String>{
    if path==root || !path.starts_with(root) || fs::canonicalize(root).ok().as_deref()!=Some(root)
        || fs::canonicalize(path).ok().as_deref()!=Some(path) {
        return Err("目录已移动或超出工作范围".into());
    }
    let meta=fs::symlink_metadata(path).map_err(|e|e.to_string())?;
    if !meta.is_dir() || reparse(&meta){return Err("禁止重命名链接目录".into());}
    let name=path.file_name().and_then(|n|n.to_str()).and_then(|s|s.strip_prefix(MARK_PREFIX)).filter(|n|!n.is_empty()).ok_or("目录没有 FLK 标记")?;
    let to=path.with_file_name(name);
    match fs::symlink_metadata(&to){
        Ok(_)=>return Err("原目录名已存在，不会覆盖".into()),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
        Err(e)=>return Err(e.to_string()),
    }
    fs::rename(path,&to).map_err(|e|e.to_string())?;
    Ok(to)
}
pub fn confirm_false_positive(root:&Path,folder:&Folder)->Result<String,String>{
    let sig=live_signature(root,&folder.path)?;
    if let Some(old)=folder.snapshot.as_ref().and_then(|s|signature(s)){
        if old!=sig {return Err("音频目录已变化，请重新扫描".into());}
    }
    Ok(sig)
}
pub const MARK_PREFIX: &str = "☠ ";
pub fn is_marked(path: &Path) -> bool {
    path.file_name().is_some_and(|n|n.to_string_lossy().starts_with(MARK_PREFIX))
}
pub fn remap_path(path: &Path, from: &Path, to: &Path) -> PathBuf {
    match path.strip_prefix(from) {
        Ok(tail) if tail.as_os_str().is_empty()=>to.to_path_buf(),
        Ok(tail)=>to.join(tail),
        Err(_)=>path.to_path_buf(),
    }
}
pub fn remap_folder(folder: &mut Folder, from: &Path, to: &Path) -> bool {
    let mut changed=false;
    if folder.path.starts_with(from) {
        folder.path=remap_path(&folder.path,from,to);
        for row in &mut folder.rows { row.path=remap_path(&row.path,from,to); }
        changed=true;
    } else if from.parent()==Some(folder.path.as_path()) {
        // A renamed child changes the deletion snapshot of its immediate parent.
        folder.snapshot=None;
        changed=true;
    }
    changed
}
pub fn markable(root: &Path, folder: &Folder) -> bool {
    folder.matches && folder.path!=root && folder.path.starts_with(root)
}
pub fn mark_folder(root: &Path, folder: &Folder) -> Result<Option<PathBuf>,String> {
    if !markable(root,folder) {return Err("禁止标记工作根目录或范围外目录".into());}
    let path=&folder.path;
    if fs::canonicalize(root).ok().as_deref()!=Some(root)
        || fs::canonicalize(path).ok().as_ref()!=Some(path) {
        return Err("目录不存在或已被移动/重定向".into());
    }
    let meta=fs::symlink_metadata(path).map_err(|e|e.to_string())?;
    if !meta.is_dir() || reparse(&meta) {return Err("禁止标记链接或非普通目录".into());}
    if is_marked(path) {return Ok(None);}
    // A loaded old report may have no deletion snapshot. Marking is a reversible
    // rename, not deletion; when a snapshot exists, reject changed audio metadata.
    if let Some(old)=folder.snapshot.as_ref().and_then(|s|signature(s)) {
        let (_, current, _)=list(path).map_err(|e|e.to_string())?;
        if signature(&current).as_ref()!=Some(&old) {return Err("音频目录已变化，请重新扫描后标记".into());}
    }
    let mut name=std::ffi::OsString::from(MARK_PREFIX);
    name.push(path.file_name().ok_or("无效目录名称")?);
    let to=path.with_file_name(name);
    match fs::symlink_metadata(&to) {
        Ok(_)=>return Err("同名标记目录已存在，不会覆盖".into()),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
        Err(e)=>return Err(e.to_string()),
    }
    fs::rename(path,&to).map_err(|e|e.to_string())?;
    Ok(Some(to))
}
pub fn deletable(root: &Path, f: &Folder) -> bool {
    f.matches && f.path != root && f.path.starts_with(root)
        && f.snapshot.as_ref().is_some_and(|s| s.iter().all(|e| !e.dir && !e.link))
}
pub fn delete_folder(root: &Path, f: &Folder, permanent: bool) -> Result<(), String> {
    if !deletable(root, f) { return Err("禁止删除根目录、含子目录或重解析点的目录".into()); }
    if fs::canonicalize(root).ok().as_deref() != Some(root)
        || fs::canonicalize(&f.path).ok().as_ref() != Some(&f.path) {
        return Err("目录路径已变化，请重新扫描".into());
    }
    let (_, current, _) = list(&f.path).map_err(|e| e.to_string())?;
    if Some(&current) != f.snapshot.as_ref() { return Err("目录内容已变化，请重新扫描".into()); }
    if permanent {
        // Never recursively delete a folder. Only remove verified direct regular files.
        for entry in current {
            let p = f.path.join(&entry.name);
            let m = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
            if reparse(&m) || !m.is_file() || m.len() != entry.len || m.modified().ok() != entry.modified {
                return Err(format!("文件已改变，停止删除: {}", p.display()));
            }
            fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        fs::remove_dir(&f.path).map_err(|e| e.to_string())
    } else {
        trash::delete(&f.path).map_err(|e| format!("回收站删除失败: {e}；未自动永久删除"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn sampling() {
        assert!(sample_indices(0,3).is_empty());
        assert_eq!(sample_indices(2,3), vec![0,1]);
        assert_eq!(sample_indices(7,3), vec![0,3,6]);
        assert_eq!(sample_indices(10,1), vec![5]);
    }
    #[test] fn folder_rules() {
        assert!(qualifies(true,3,3,12,80));
        assert!(!qualifies(true,2,3,12,80));
        assert!(qualifies(false,8,10,10,80));
        assert!(!qualifies(false,7,10,10,80));
        assert!(!qualifies(false,8,9,10,80));
        assert!(!qualifies(false,0,0,0,80));
    }
    #[test] fn fake_types() {
        let mut o=Options {quick:true,samples:3,threshold:80,narrowed:false,upsampled:false,jobs:1};
        assert!(o.fake(Finding::Suspect)); assert!(o.fake(Finding::DsdSuspicious));
        assert!(!o.fake(Finding::Unknown)); assert!(!o.fake(Finding::Error)); assert!(!o.fake(Finding::KnownLossy));
        assert!(!o.fake(Finding::Narrowed)); o.narrowed=true; assert!(o.fake(Finding::Narrowed));
        assert!(!o.fake(Finding::Upsampled)); o.upsampled=true; assert!(o.fake(Finding::Upsampled));
    }
    fn tone(path: &Path, hz: f64) {
        // Deterministic synthetic test signal, no copyrighted audio.
        let rate=44100u32; let n=16384u32;
        let mut data=Vec::new();
        data.extend_from_slice(b"RIFF"); data.extend_from_slice(&(36+n*2).to_le_bytes()); data.extend_from_slice(b"WAVEfmt ");
        data.extend_from_slice(&16u32.to_le_bytes()); data.extend_from_slice(&1u16.to_le_bytes()); data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&rate.to_le_bytes()); data.extend_from_slice(&(rate*2).to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes()); data.extend_from_slice(&16u16.to_le_bytes());
        data.extend_from_slice(b"data"); data.extend_from_slice(&(n*2).to_le_bytes());
        for i in 0..n {
            let x=(12000.0*(std::f64::consts::TAU*hz*i as f64/rate as f64).sin()).round() as i16;
            data.extend_from_slice(&x.to_le_bytes());
        }
        fs::write(path,data).unwrap();
    }
    #[test] fn scan_modes_and_independent_directories() {
        let tmp=tempfile::tempdir().unwrap(); let root=tmp.path().canonicalize().unwrap();
        let album=root.join("album"); let child=album.join("child");
        fs::create_dir_all(&child).unwrap();
        for i in 0..5 { tone(&album.join(format!("{i}.wav")),if i%2==0{10000.0}else{20500.0}); }
        tone(&child.join("fake.wav"),10000.0); tone(&root.join("root.wav"),10000.0);
        let mut opts=Options{quick:true,samples:3,threshold:80,narrowed:false,upsampled:false,jobs:2};
        let cancel=AtomicBool::new(false);
        let (tx,rx)=std::sync::mpsc::channel();
        assert!(run(root.clone(),None,opts,false,&cancel,&tx,None,false).unwrap().is_empty());
        let quick:Vec<_>=rx.try_iter().filter_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).collect();
        assert_eq!(quick.len(),3);
        let f=quick.iter().find(|f|f.path==album).unwrap();
        assert_eq!((f.fake,f.checked,f.rows.len()),(3,3,5));
        assert!(!deletable(&root,f));
        opts.quick=false;
        let (tx,rx)=std::sync::mpsc::channel();
        assert!(run(root.clone(),None,opts,false,&cancel,&tx,None,false).unwrap().is_empty());
        let full:Vec<_>=rx.try_iter().filter_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).collect();
        assert_eq!(full.len(),2);
        assert!(full.iter().any(|f|f.path==child));
        assert!(!full.iter().any(|f|f.path==album));
        cancel.store(true,Ordering::Relaxed);
        let (tx,rx)=std::sync::mpsc::channel();
        run(root,None,opts,false,&cancel,&tx,None,false).unwrap();
        assert!(!rx.try_iter().any(|e|matches!(e,Event::Folder(_))));
    }
    #[test] fn directory_cache_hits_changes_modes_and_failures() {
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().join("music");
        fs::create_dir(&root).unwrap();
        let root=root.canonicalize().unwrap();
        let album=root.join("album");
        let child=album.join("child");
        fs::create_dir_all(&child).unwrap();
        tone(&album.join("a.wav"),10000.0);
        tone(&child.join("b.wav"),20500.0);
        let cache_path=tmp.path().join("FLK.cache.json");
        let mut opts=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let cancel=AtomicBool::new(false);
        let scan = |opts, bypass| {
            let (tx,rx)=std::sync::mpsc::channel();
            let errors=run(root.clone(),None,opts,false,&cancel,&tx,Some(&cache_path),bypass).unwrap();
            (rx.try_iter().collect::<Vec<_>>(),errors)
        };
        let counts=|events: &[Event]| {
            events.iter().find_map(|e| if let Event::Plan{dirs,files,cached,..}=e {Some((*dirs,*files,*cached))}else{None}).unwrap()
        };
        let (events,errors)=scan(opts,false);
        assert!(errors.is_empty());
        assert_eq!(counts(&events),(2,2,0));
        let cache=Cache::load(&cache_path).unwrap();
        assert_eq!(cache.entries.len(),2);
        assert!(cache.entries[&album].matched);
        assert!(!cache.entries[&child].matched);
        let (events,errors)=scan(opts,false);
        assert!(errors.is_empty());
        assert_eq!(counts(&events),(0,0,2));
        assert!(!events.iter().any(|e|matches!(e,Event::Progress)));
        // Changed descendant does not invalidate its parent's independent scan.
        tone(&child.join("c.wav"),10000.0);
        assert_eq!(counts(&scan(opts,false).0),(1,1,1));
        // Change file contents in place, preserving file length and directory entries.
        tone(&album.join("a.wav"),20500.0);
        fs::OpenOptions::new().write(true).open(album.join("a.wav")).unwrap()
            .set_modified(SystemTime::now()+std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(counts(&scan(opts,false).0),(1,1,1));
        assert!(!Cache::load(&cache_path).unwrap().entries[&album].matched);
        // A mode change or explicit bypass scans whole independent directories again.
        opts.quick=false;
        assert_eq!(counts(&scan(opts,false).0),(2,3,0));
        assert_eq!(counts(&scan(opts,true).0),(2,3,0));
        // A failed directory must be retried next time, other albums still hit.
        fs::write(child.join("bad.flac"),b"not audio").unwrap();
        let (events,errors)=scan(opts,false);
        assert_eq!(counts(&events),(1,3,1));
        assert!(!errors.is_empty());
        assert!(!Cache::load(&cache_path).unwrap().entries.contains_key(&child));
        assert_eq!(counts(&scan(opts,false).0),(1,3,1));
    }
    #[test] fn stop_preserves_completed_directory_and_checkpoint() {
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().join("music");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        let root=root.canonicalize().unwrap();
        tone(&root.join("a/one.wav"),10000.0);
        tone(&root.join("b/two.wav"),10000.0);
        let cache=tmp.path().join("cache.json");
        let opts=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let (tx,rx)=std::sync::mpsc::channel();
        let cancel=AtomicBool::new(false);
        let errors=run_with_inspector(root.clone(),None,opts,false,&cancel,&tx,Some(&cache),false,|path|{
            let result=lossless_checker::inspect(path);
            cancel.store(true,Ordering::Relaxed);
            result
        }).unwrap();
        assert!(errors.is_empty());
        let entries=Cache::load(&cache).unwrap().entries;
        assert_eq!(entries.len(),1);
        assert_eq!(rx.try_iter().filter(|e|matches!(e,Event::Marked)).count(),1);
        cancel.store(false,Ordering::Relaxed);
        let (tx,rx)=std::sync::mpsc::channel();
        assert!(run(root,None,opts,false,&cancel,&tx,Some(&cache),false).unwrap().is_empty());
        assert!(rx.try_iter().any(|e|matches!(e,Event::Plan{cached:1,files:1,..})));
        assert_eq!(Cache::load(&cache).unwrap().entries.len(),2);
    }
    #[test] fn checkpoint_persists_during_scan() {
        let tmp=tempfile::tempdir().unwrap();
        let path=tmp.path().join("cache.json");
        let opts=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let marker=Marker{signature:"a".into(),rule:opts.into(),matched:false};
        let mut cp=Checkpoint{cache:Cache::default(),path:Some(&path),last:None};
        cp.mark(tmp.path().join("one"),marker.clone()).unwrap();
        assert_eq!(Cache::load(&path).unwrap().entries.len(),1);
        cp.last=Some(Instant::now()-Duration::from_secs(6));
        cp.mark(tmp.path().join("two"),marker.clone()).unwrap();
        assert_eq!(Cache::load(&path).unwrap().entries.len(),2);
        cp.mark(tmp.path().join("three"),marker).unwrap();
        cp.finish().unwrap();
        assert_eq!(Cache::load(&path).unwrap().entries.len(),3);
    }
    #[test] fn saved_results_roundtrip_and_live_delete_guard() {
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().join("music");
        let dir=root.join("album");
        fs::create_dir_all(&dir).unwrap();
        let root=root.canonicalize().unwrap();
        let dir=root.join("album");
        tone(&dir.join("a.wav"),10000.0);
        let opts=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let (tx,rx)=std::sync::mpsc::channel();
        run(root.clone(),None,opts,false,&AtomicBool::new(false),&tx,None,false).unwrap();
        let f=rx.try_iter().find_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).unwrap();
        let path=tmp.path().join("saved.flk.json");
        ResultList::new(root.clone(),vec![f]).save(&path).unwrap();
        let list=ResultList::load(&path).unwrap();
        let f=&list.folders[0];
        assert_eq!(f.path,dir);
        assert!(deletable(&root,f));
        fs::write(dir.join("new.txt"),b"new").unwrap();
        assert!(delete_folder(&root,f,true).is_err());
        assert!(dir.join("a.wav").exists());
        let mut json:serde_json::Value=serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        json["engine"]=serde_json::Value::String("old".into());
        fs::write(&path,serde_json::to_vec(&json).unwrap()).unwrap();
        let f=ResultList::load(&path).unwrap().folders.remove(0);
        assert!(!deletable(&root,&f));
        assert!(f.rows[0].inspection.is_some());
    }
    #[test] fn manual_false_positives_survive_modes_and_history_but_not_changes_or_bypass() {
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().join("music");
        fs::create_dir_all(root.join("album")).unwrap();
        let root=root.canonicalize().unwrap();
        let album=root.join("album");
        tone(&album.join("a.wav"),10000.0);
        let cache_path=tmp.path().join("cache.json");
        let quick=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let full=Options{quick:false,..quick};
        let scan=|opts,bypass|{
            let (tx,rx)=std::sync::mpsc::channel();
            assert!(run(root.clone(),None,opts,false,&AtomicBool::new(false),&tx,Some(&cache_path),bypass).unwrap().is_empty());
            rx.try_iter().collect::<Vec<_>>()
        };
        let f=scan(quick,false).into_iter().find_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).unwrap();
        let confirm=|f:&Folder|{
            let mut c=Cache::load(&cache_path).unwrap();
            c.entries.remove(&f.path);
            c.false_positives.insert(f.path.clone(),confirm_false_positive(&root,f).unwrap());
            c.save(&cache_path).unwrap();
        };
        confirm(&f);
        let mut report=ResultList::new(root.clone(),vec![f.clone()]);
        let c=Cache::load(&cache_path).unwrap();
        assert_eq!(c.suppress_confirmed(&mut report),vec![album.clone()]);
        assert!(report.folders.is_empty());
        assert!(scan(full,false).iter().any(|e|matches!(e,Event::Cached{marker,..} if !marker.matched)));
        assert!(!scan(quick,false).iter().any(|e|matches!(e,Event::Progress)));
        let f=scan(full,true).into_iter().find_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).unwrap();
        assert!(!Cache::load(&cache_path).unwrap().false_positives.contains_key(&album));
        confirm(&f);
        tone(&album.join("b.wav"),10000.0);
        assert!(confirm_false_positive(&root,&f).is_err());
        let mut report=ResultList::new(root.clone(),vec![f]);
        assert!(Cache::load(&cache_path).unwrap().suppress_confirmed(&mut report).is_empty());
        assert!(scan(full,false).iter().any(|e|matches!(e,Event::Folder(_))));
        assert!(!Cache::load(&cache_path).unwrap().false_positives.contains_key(&album));
    }
    #[test] fn parent_groups_and_cross_volume_pending_tracking(){
        use crate::{review,moves};
        let tmp=tempfile::tempdir().unwrap();let root=tmp.path().join("music");let dest=tmp.path().join("outside");
        fs::create_dir_all(root.join("series/a")).unwrap();fs::create_dir_all(root.join("series/b")).unwrap();fs::create_dir_all(&dest).unwrap();
        let root=root.canonicalize().unwrap();let dest=dest.canonicalize().unwrap();
        let parent=root.join("series");let a=parent.join("a");let b=parent.join("b");
        tone(&a.join("1.wav"),10000.0);tone(&b.join("2.wav"),10000.0);
        let opts=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let cache=tmp.path().join("cache.json");let history=tmp.path().join("history");
        let scan=|bypass|{
            let (tx,rx)=std::sync::mpsc::channel();
            let errors=run(root.clone(),None,opts,false,&AtomicBool::new(false),&tx,Some(&cache),bypass).unwrap();assert!(errors.is_empty(),"{errors:?}");
            rx.try_iter().filter_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).collect::<Vec<_>>()
        };
        let results=scan(false);assert_eq!(results.len(),2);
        let saved=crate::persistence::save_history(&history,ResultList::new(root.clone(),results.clone())).unwrap();
        let pending=results.iter().map(|f|(f.path.clone(),f.clone())).collect();
        let targets=review::parent_targets(&root,vec![a.clone(),b.clone()]);
        assert_eq!(targets,vec![parent.clone()]);
        assert!(review::parent_targets(&root,vec![parent.clone()]).is_empty());
        let plan=review::plan_parent(&cache,&root,targets,pending,ReviewKind::Marked,opts).unwrap();assert_eq!(plan.groups[0].members.len(),2);
        assert!(matches!(review::apply_parent(&cache,&history,plan),Event::Reviewed{ref errors,..} if errors.is_empty()));
        let marked=root.join("☠ series");assert!(marked.join("a/1.wav").exists()&&!parent.exists());
        assert!(scan(true).is_empty());
        assert!(matches!(review::reset(&cache,&history,vec![marked]),Event::Reviewed{ref errors,ref restored,..} if errors.is_empty()&&restored.len()==2));
        let results=scan(false);assert_eq!(results.len(),2);
        let fa=results.iter().find(|f|f.path==a).unwrap().clone();
        let m=moves::move_selected(&cache,&history,Some(root.clone()),results,vec![a.clone()],dest.clone(),true);
        assert!(matches!(m,Event::Moved{ref errors,ref moves,..} if errors.is_empty()&&moves.len()==1));
        let outside=dest.join("a");assert!(!a.exists()&&outside.join("1.wav").exists());
        assert_eq!(fs::metadata(outside.join("1.wav")).unwrap().len(),fa.rows[0].bytes);
        let report=crate::persistence::load_history(&history,&saved).unwrap();
        assert!(report.folders.iter().any(|f|f.path==outside));
        assert!(scan(false).iter().any(|f|f.path==outside));
        fs::create_dir_all(root.join("origin")).unwrap();
        let orig=root.join("origin").canonicalize().unwrap();
        let pending:Vec<_>=scan(false);
        // Collision never overwrites either side.
        fs::create_dir_all(orig.join("a")).unwrap();
        assert!(matches!(moves::move_selected(&cache,&history,Some(root.clone()),pending,vec![outside.clone()],orig,true),Event::Moved{ref errors,ref moves,..} if !errors.is_empty()&&moves.is_empty()));
        assert!(outside.join("1.wav").exists());
    }
    #[test] fn parent_false_positive_new_or_changed_member_is_not_suppressed(){
        let tmp=tempfile::tempdir().unwrap();let root=tmp.path().join("music");
        fs::create_dir_all(root.join("series/a")).unwrap();fs::create_dir_all(root.join("series/b")).unwrap();
        let root=root.canonicalize().unwrap();let a=root.join("series/a");let b=root.join("series/b");
        tone(&a.join("a.wav"),10000.0);tone(&b.join("b.wav"),10000.0);
        let opts=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let path=tmp.path().join("cache.json");let history=tmp.path().join("history");
        let scan=||{let(tx,rx)=std::sync::mpsc::channel();run(root.clone(),None,opts,false,&AtomicBool::new(false),&tx,Some(&path),false).unwrap();rx.try_iter().filter_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).collect::<Vec<_>>()};
        let f=scan();let plan=crate::review::plan_parent(&path,&root,vec![root.join("series")],f.into_iter().map(|f|(f.path.clone(),f)).collect(),ReviewKind::FalsePositive,opts).unwrap();
        assert!(matches!(crate::review::apply_parent(&path,&history,plan),Event::Reviewed{ref errors,..} if errors.is_empty()));
        assert!(scan().is_empty());
        let dest=tmp.path().join("outside");fs::create_dir(&dest).unwrap();let dest=dest.canonicalize().unwrap();
        assert!(matches!(crate::moves::move_selected(&path,&history,Some(root.clone()),vec![],vec![root.join("series")],dest.clone(),true),Event::Moved{ref errors,..} if errors.is_empty()));
        let series=dest.join("series");let a=series.join("a");
        assert!(scan().is_empty());
        tone(&a.join("new.wav"),10000.0);
        let new=series.join("c");fs::create_dir(&new).unwrap();tone(&new.join("c.wav"),10000.0);
        let found=scan();
        assert!(found.iter().any(|f|f.path==a));
        assert!(found.iter().any(|f|f.path==new));
        let c=Cache::load(&path).unwrap();assert_eq!(c.reviews[&series].members.len(),1);
        assert_eq!(c.tracked.get(&a),Some(&root));assert_eq!(c.tracked.get(&new),Some(&root));
    }
    #[test] fn review_catalog_migrates_older_cache_without_history(){
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().join("music");fs::create_dir_all(root.join("☠ legacy")).unwrap();fs::create_dir_all(root.join("legacy-fp")).unwrap();
        let root=root.canonicalize().unwrap();let marked=root.join("☠ legacy");let fp=root.join("legacy-fp");
        tone(&marked.join("a.wav"),10000.0);tone(&fp.join("b.wav"),10000.0);
        let opts=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let path=tmp.path().join("cache.json");let history=tmp.path().join("history");
        let mut cache=Cache::default();
        cache.entries.insert(marked.clone(),Marker{signature:live_signature(&root,&marked).unwrap(),rule:opts.into(),matched:true});
        cache.false_positives.insert(fp.clone(),live_signature(&root,&fp).unwrap());
        cache.save(&path).unwrap();
        let catalog=crate::review::catalog(&path,&history,opts).unwrap();
        assert_eq!(catalog.len(),2);
        assert!(catalog.iter().any(|r|r.kind==ReviewKind::Marked && r.folder.path==marked));
        assert!(catalog.iter().any(|r|r.kind==ReviewKind::FalsePositive && r.folder.path==fp));
        assert!(matches!(crate::review::reset(&path,&history,vec![marked,fp]),Event::Reviewed{recheck:2,ref errors,..} if errors.is_empty()));
        assert!(root.join("legacy").exists());
        assert!(Cache::load(&path).unwrap().reviews.is_empty());
    }
    #[test] fn review_pages_reset_and_restore() {
        use crate::review;
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().join("music");
        fs::create_dir_all(root.join("a")).unwrap();fs::create_dir_all(root.join("b")).unwrap();
        let root=root.canonicalize().unwrap();let a=root.join("a");let b=root.join("b");
        tone(&a.join("1.wav"),10000.0);tone(&b.join("2.wav"),10000.0);
        let opts=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let cache_path=tmp.path().join("cache.json");let history=tmp.path().join("history");
        let scan=|bypass|{
            let (tx,rx)=std::sync::mpsc::channel();
            assert!(run(root.clone(),None,opts,false,&AtomicBool::new(false),&tx,Some(&cache_path),bypass).unwrap().is_empty());
            rx.try_iter().collect::<Vec<_>>()
        };
        let folders:Vec<_>=scan(false).into_iter().filter_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).collect();
        assert_eq!(folders.len(),2);
        let saved=crate::persistence::save_history(&history,ResultList::new(root.clone(),folders.clone())).unwrap();
        let fa=folders.iter().find(|f|f.path==a).unwrap().clone();
        let fb=folders.iter().find(|f|f.path==b).unwrap().clone();
        assert!(matches!(review::apply(&cache_path,&history,&root,vec![fa],ReviewKind::Marked),Event::Reviewed{ref errors,ref removed,..} if errors.is_empty() && removed.len()==1));
        assert!(matches!(review::apply(&cache_path,&history,&root,vec![fb],ReviewKind::FalsePositive),Event::Reviewed{ref errors,ref removed,..} if errors.is_empty() && removed.len()==1));
        let marked=root.join("☠ a");
        assert!(marked.exists() && !a.exists());
        let catalog=review::catalog(&cache_path,&history,opts).unwrap();
        assert_eq!(catalog.len(),2);
        let mut report=crate::persistence::load_history(&history,&saved).unwrap();
        assert_eq!(Cache::load(&cache_path).unwrap().suppress_confirmed(&mut report).len(),2);
        assert!(!scan(false).iter().any(|e|matches!(e,Event::Folder(_))));
        fs::create_dir(&a).unwrap();
        assert!(matches!(review::reset(&cache_path,&history,vec![marked.clone()]),Event::Reviewed{ref errors,ref removed,..} if !errors.is_empty() && removed.is_empty()));
        fs::remove_dir(&a).unwrap();
        assert!(matches!(review::reset(&cache_path,&history,vec![marked.clone(),b.clone()]),Event::Reviewed{ref errors,ref restored,recheck:0,..} if errors.is_empty() && restored.len()==2));
        assert!(a.exists() && !marked.exists());
        let cache=Cache::load(&cache_path).unwrap();
        assert!(cache.reviews.is_empty() && cache.false_positives.is_empty());
        assert_eq!(cache.restored.len(),2);
        let report=crate::persistence::load_history(&history,&saved).unwrap();
        assert!(report.folders.iter().all(|f|f.path.exists() && f.rows.iter().all(|r|r.path.exists())));
        let events=scan(false);
        assert_eq!(events.iter().filter(|e|matches!(e,Event::Folder(_))).count(),2);
        assert!(!events.iter().any(|e|matches!(e,Event::Progress)));
        let f=cache.restored[&b].folder.clone();
        review::apply(&cache_path,&history,&root,vec![f],ReviewKind::FalsePositive);
        tone(&b.join("new.wav"),10000.0);
        assert!(matches!(review::reset(&cache_path,&history,vec![b.clone()]),Event::Reviewed{recheck:1,ref restored,..} if restored.is_empty()));
        assert!(scan(false).iter().any(|e|matches!(e,Event::Folder(f) if f.path==b)));
    }
    #[test] fn marking_loaded_results_and_paths() {
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path().join("music");
        let dir=root.join("album");
        let child=dir.join("disc");
        fs::create_dir_all(&child).unwrap();
        let root=root.canonicalize().unwrap();
        let dir=root.join("album");
        let child=dir.join("disc");
        tone(&dir.join("a.wav"),10000.0);
        tone(&child.join("b.wav"),10000.0);
        let opts=Options{quick:true,samples:1,threshold:80,narrowed:false,upsampled:false,jobs:1};
        let cpath=tmp.path().join("cache.json");
        let (tx,rx)=std::sync::mpsc::channel();
        run(root.clone(),None,opts,false,&AtomicBool::new(false),&tx,Some(&cpath),false).unwrap();
        let folders:Vec<_>=rx.try_iter().filter_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).collect();
        assert_eq!(folders.len(),2);
        let history=tmp.path().join("history");
        let report=crate::persistence::save_history(&history,ResultList::new(root.clone(),folders)).unwrap();
        let mut loaded=crate::persistence::load_history(&history,&report).unwrap().folders;
        let f=loaded.iter().find(|f| f.path==child).unwrap();
        // A destination collision is safe, even if the destination is empty.
        let collision=dir.join("☠ disc");
        fs::create_dir(&collision).unwrap();
        assert!(mark_folder(&root,f).is_err());
        fs::remove_dir(&collision).unwrap();
        let to=mark_folder(&root,f).unwrap().unwrap();
        assert_eq!(to,collision);
        let mut moves=vec![(child.clone(),to.clone())];
        for f in &mut loaded{remap_folder(f,&child,&to);}
        let f=loaded.iter().find(|f|f.path==to).unwrap();
        assert_eq!(mark_folder(&root,f).unwrap(),None);
        assert!(f.rows[0].path.exists());
        assert!(deletable(&root,f));
        let f=loaded.iter().find(|f|f.path==dir).unwrap();
        let parent_to=mark_folder(&root,f).unwrap().unwrap();
        moves.push((dir.clone(),parent_to.clone()));
        let mut cache=Cache::load(&cpath).unwrap();
        cache.remap(&moves);
        assert!(cache.entries.contains_key(&parent_to.join("☠ disc")));
        assert!(!cache.entries.contains_key(&child));
        assert!(crate::persistence::remap_history(&history,&moves).is_empty());
        let reloaded=crate::persistence::load_history(&history,&report).unwrap();
        assert!(reloaded.folders.iter().all(|f|f.path.exists() && f.rows.iter().all(|r|r.path.exists())));
        assert!(reloaded.folders.iter().any(|f|f.path==parent_to.join("☠ disc")));
        assert_eq!(reloaded.folders.len(),2);
    }
    #[test] fn deletion_guards() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dir = root.join("album");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("test.flac"), b"test").unwrap();
        let (rows, stamps, _) = list(&dir).unwrap();
        let folder = Folder { path: dir.clone(), rows, snapshot: Some(stamps), quick: true, fake: 1, checked: 1, matches: true,
            options: Options { quick:true,samples:3,threshold:80,narrowed:false,upsampled:false,jobs:1 } };
        assert!(deletable(&root,&folder));
        fs::write(dir.join("new.txt"), b"new").unwrap();
        assert!(delete_folder(&root,&folder,true).is_err());
        assert!(dir.join("test.flac").exists());
        let mut root_folder=folder.clone(); root_folder.path=root.clone();
        assert!(delete_folder(&root,&root_folder,true).is_err());
        fs::remove_file(dir.join("new.txt")).unwrap();
        fs::create_dir(dir.join("child")).unwrap();
        let (_, stamps, _) = list(&dir).unwrap();
        let mut parent=folder.clone(); parent.snapshot=Some(stamps);
        assert!(!deletable(&root,&parent));
        assert!(delete_folder(&root,&parent,true).is_err());
        fs::remove_dir(dir.join("child")).unwrap();
        let (_, stamps, _) = list(&dir).unwrap();
        let mut verified=folder; verified.snapshot=Some(stamps);
        delete_folder(&root,&verified,true).unwrap();
        assert!(!dir.exists()); assert!(root.exists());
    }
}
