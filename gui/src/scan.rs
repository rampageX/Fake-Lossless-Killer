use lossless_checker::{Finding, Inspection};
use rayon::prelude::*;
use std::{collections::BTreeSet, fs, path::{Path, PathBuf}, sync::{atomic::{AtomicBool, Ordering}, mpsc::Sender, Mutex}, time::SystemTime};

#[derive(Clone, Copy, Debug)]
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    name: std::ffi::OsString,
    len: u64,
    modified: Option<SystemTime>,
    dir: bool,
    link: bool,
}
#[derive(Clone)]
pub struct Row {
    pub path: PathBuf,
    pub bytes: u64,
    pub inspection: Option<Inspection>,
}
#[derive(Clone)]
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
    Plan { root: PathBuf, dirs: usize, files: usize },
    Progress,
    Folder(Folder),
    Done { cancelled: bool, errors: Vec<String> },
    Deleted { removed: Vec<PathBuf>, errors: Vec<String> },
}
fn reparse(meta: &fs::Metadata) -> bool {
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
fn list(dir: &Path) -> std::io::Result<(Vec<Row>, Vec<Stamp>, Vec<PathBuf>)> {
    let mut rows = Vec::new();
    let mut stamps = Vec::new();
    let mut children = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        let link = reparse(&meta);
        let is_dir = meta.is_dir();
        if !link && is_dir { children.push(path.clone()); }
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
pub fn run(root: PathBuf, only: Option<PathBuf>, mut opts: Options, auto: bool, cancel: &AtomicBool, tx: &Sender<Event>) -> Result<Vec<String>, String> {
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
    let mut files = 0;
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) { break; }
        if !dir.starts_with(&root) || fs::canonicalize(&dir).ok().as_ref() != Some(&dir) {
            errors.push(format!("跳过已移动/重定向目录: {}", dir.display()));
            continue;
        }
        match list(&dir) {
            Ok((rows, stamps, children)) => {
                if !single { stack.extend(children.into_iter().rev()); }
                if !rows.is_empty() {
                    let indices = if opts.quick { sample_indices(rows.len(), opts.samples) } else { (0..rows.len()).collect() };
                    files += indices.len();
                    plans.push((dir, rows, stamps, indices));
                } else if single {
                    let _ = tx.send(Event::Folder(Folder { path: dir, rows, snapshot: Some(stamps), quick: opts.quick, fake: 0, checked: 0, matches: false, options: opts }));
                }
            }
            Err(e) => errors.push(format!("{}: {e}", dir.display())),
        }
    }
    let _ = tx.send(Event::Plan { root, dirs: plans.len(), files });
    let decode_errors = Mutex::new(Vec::<String>::new());
    let pool = rayon::ThreadPoolBuilder::new().num_threads(opts.jobs).build().map_err(|e| e.to_string())?;
    pool.install(|| {
        plans.into_par_iter().for_each(|(path, mut rows, stamps, indices)| {
            if cancel.load(Ordering::Relaxed) { return; }
            let chosen: BTreeSet<usize> = indices.into_iter().collect();
            rows.par_iter_mut().enumerate().for_each(|(i, row)| {
                if !chosen.contains(&i) || cancel.load(Ordering::Relaxed) { return; }
                let result = std::panic::catch_unwind(|| lossless_checker::inspect(&row.path))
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
            if matches || single {
                let _ = tx.send(Event::Folder(Folder { path, rows, snapshot: Some(stamps), quick: opts.quick, fake, checked, matches, options: opts }));
            }
        });
    });
    errors.extend(decode_errors.into_inner().unwrap_or_default());
    Ok(errors)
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
        assert!(run(root.clone(),None,opts,false,&cancel,&tx).unwrap().is_empty());
        let quick:Vec<_>=rx.try_iter().filter_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).collect();
        assert_eq!(quick.len(),3);
        let f=quick.iter().find(|f|f.path==album).unwrap();
        assert_eq!((f.fake,f.checked,f.rows.len()),(3,3,5));
        assert!(!deletable(&root,f));
        opts.quick=false;
        let (tx,rx)=std::sync::mpsc::channel();
        assert!(run(root.clone(),None,opts,false,&cancel,&tx).unwrap().is_empty());
        let full:Vec<_>=rx.try_iter().filter_map(|e|if let Event::Folder(f)=e{Some(f)}else{None}).collect();
        assert_eq!(full.len(),2);
        assert!(full.iter().any(|f|f.path==child));
        assert!(!full.iter().any(|f|f.path==album));
        cancel.store(true,Ordering::Relaxed);
        let (tx,rx)=std::sync::mpsc::channel();
        run(root,None,opts,false,&cancel,&tx).unwrap();
        assert!(!rx.try_iter().any(|e|matches!(e,Event::Folder(_))));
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
