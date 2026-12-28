//! Whole-directory transfers with no replacement. Cross-volume copies are staged,
//! byte-verified, and retained on both disks until tracking has been committed.
use crate::{persistence::{self,Cache,Review,ReviewKind,ENGINE},scan::{self,Folder,Event}};
use std::{fs,path::{Path,PathBuf},io::{Read,BufReader},sync::atomic::{AtomicU64,Ordering},time::SystemTime};
static SERIAL:AtomicU64=AtomicU64::new(0);
#[derive(Clone,Debug,PartialEq,Eq)]
struct Item{rel:PathBuf,dir:bool,len:u64,modified:Option<SystemTime>}
fn ordinary(p:&Path)->Result<fs::Metadata,String>{
    let m=fs::symlink_metadata(p).map_err(|e|format!("{}: {e}",p.display()))?;
    if scan::reparse(&m) || !(m.is_file()||m.is_dir()){return Err(format!("链接或特殊文件不允许移动: {}",p.display()));}
    Ok(m)
}
fn inventory(root:&Path)->Result<Vec<Item>,String>{
    let mut out=vec![];let mut stack=vec![PathBuf::new()];
    while let Some(rel)=stack.pop(){
        let p=root.join(&rel);let m=ordinary(&p)?;
        if m.is_dir(){
            for e in fs::read_dir(&p).map_err(|e|e.to_string())?{let e=e.map_err(|e|e.to_string())?;stack.push(rel.join(e.file_name()));}
        }
        out.push(Item{rel,dir:m.is_dir(),len:if m.is_dir(){0}else{m.len()},modified:if m.is_dir(){None}else{m.modified().ok()}});
    }
    out.sort_by(|a,b|a.rel.cmp(&b.rel));Ok(out)
}
fn unique(parent:&Path)->Result<PathBuf,String>{
    loop{
        let p=parent.join(format!(".flk-transfer-{}-{}",std::process::id(),SERIAL.fetch_add(1,Ordering::Relaxed)));
        match fs::symlink_metadata(&p){Ok(_)=>{},Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(p),Err(e)=>return Err(e.to_string())}
    }
}
fn no_target(p:&Path)->Result<(),String>{
    match fs::symlink_metadata(p){Ok(_)=>Err(format!("目标已存在，不覆盖: {}",p.display())),Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Ok(()),Err(e)=>Err(e.to_string())}
}
fn same_file(a:&Path,b:&Path)->Result<bool,String>{
    let am=ordinary(a)?;let bm=ordinary(b)?;
    if !am.is_file()||!bm.is_file()||am.len()!=bm.len(){return Ok(false);}
    let mut a=BufReader::with_capacity(256*1024,fs::File::open(a).map_err(|e|e.to_string())?);
    let mut b=BufReader::with_capacity(256*1024,fs::File::open(b).map_err(|e|e.to_string())?);
    let (mut x,mut y)=(vec![0u8;256*1024],vec![0u8;256*1024]);
    loop{
        let n=a.read(&mut x).map_err(|e|e.to_string())?;
        b.read_exact(&mut y[..n]).map_err(|e|e.to_string())?;
        if x[..n]!=y[..n]{return Ok(false);}
        if n==0{return Ok(b.read(&mut y[..1]).map_err(|e|e.to_string())?==0);}
    }
}
fn verify(a:&Path,b:&Path,items:&[Item])->Result<(),String>{
    if inventory(a)?!=items{return Err("源目录在移动期间发生变化".into());}
    let target=inventory(b)?;
    if target.len()!=items.len()||target.iter().zip(items).any(|(a,b)|a.rel!=b.rel||a.dir!=b.dir||a.len!=b.len||a.modified!=b.modified){return Err("目标文件清单、长度或修改时间校验失败".into());}
    for i in items.iter().filter(|i|!i.dir){
        if !same_file(&a.join(&i.rel),&b.join(&i.rel))?{return Err(format!("文件内容校验失败: {}",i.rel.display()));}
    }
    if inventory(a)?!=items{return Err("源目录在校验期间发生变化".into());}
    Ok(())
}
fn copy_tree(a:&Path,b:&Path,items:&[Item])->Result<(),String>{
    for i in items.iter().filter(|i|!i.rel.as_os_str().is_empty()){
        let src=a.join(&i.rel);let dst=b.join(&i.rel);
        ordinary(&src)?;
        if i.dir{fs::create_dir(&dst).map_err(|e|e.to_string())?;}
        else{
            no_target(&dst)?;
            fs::copy(&src,&dst).map_err(|e|e.to_string())?;
            let f=fs::OpenOptions::new().write(true).open(&dst).map_err(|e|e.to_string())?;
            if let Some(t)=i.modified{f.set_modified(t).map_err(|e|e.to_string())?;}
            f.sync_all().map_err(|e|e.to_string())?;
        }
    }
    verify(a,b,items)
}
struct Transfer{from:PathBuf,to:PathBuf,backup:Option<PathBuf>,items:Vec<Item>}
impl Transfer{
    fn rollback(&self)->Result<(),String>{
        no_target(&self.from)?;
        if let Some(b)=&self.backup{fs::rename(b,&self.from).map_err(|e|e.to_string())?;return Err(format!("源目录已恢复；已校验的副本保留在 {}",self.to.display()));}
        fs::rename(&self.to,&self.from).map_err(|e|e.to_string())
    }
    fn finish(&self)->Result<(),String>{
        let Some(b)=&self.backup else{return Ok(());};
        // Entire backup is verified again before any removal. Unknown or changed files are
        // never removed recursively; failures leave the backup path for manual recovery.
        verify(b,&self.to,&self.items)?;
        for i in self.items.iter().rev(){
            let p=b.join(&i.rel);
            ordinary(&p)?;
            if i.dir{fs::remove_dir(&p).map_err(|e|e.to_string())?;}
            else{
                if !same_file(&p,&self.to.join(&i.rel))?{return Err("源备份内容变化，停止清理".into());}
                fs::remove_file(&p).map_err(|e|e.to_string())?;
            }
        }
        Ok(())
    }
}
fn transfer(from:&Path,dest:&Path,force_copy:bool)->Result<Transfer,String>{
    if fs::canonicalize(from).ok().as_deref()!=Some(from)||fs::canonicalize(dest).ok().as_deref()!=Some(dest)||!ordinary(from)?.is_dir()||!ordinary(dest)?.is_dir(){return Err("源或目标目录不存在或有重定向".into());}
    if dest.starts_with(from){return Err("不能移动到自身或其子目录".into());}
    let to=dest.join(from.file_name().ok_or("不能移动磁盘根目录")?);
    no_target(&to)?;
    let items=inventory(from)?;
    if !force_copy{
        match fs::rename(from,&to){
            Ok(())=>return Ok(Transfer{from:from.to_path_buf(),to,backup:None,items}),
            Err(e) if (cfg!(windows)&&e.raw_os_error()==Some(17))||(!cfg!(windows)&&e.raw_os_error()==Some(18))=>{},
            Err(e)=>return Err(e.to_string()),
        }
    }
    let stage=unique(dest)?;
    fs::create_dir(&stage).map_err(|e|e.to_string())?;
    if let Err(e)=copy_tree(from,&stage,&items){return Err(format!("{e}；源未删除，部分副本保留在 {}",stage.display()));}
    let parent=from.parent().ok_or("不能移动磁盘根目录")?;
    let backup=unique(parent)?;
    if let Err(e)=fs::rename(from,&backup){return Err(format!("{e}；源未删除，校验副本在 {}",stage.display()));}
    let promote=verify(&backup,&stage,&items).and_then(|_|no_target(&to)).and_then(|_|fs::rename(&stage,&to).map_err(|e|e.to_string()));
    if let Err(e)=promote{
        let restore=no_target(from).and_then(|_|fs::rename(&backup,from).map_err(|e|e.to_string()));
        return Err(format!("{e}；源恢复: {:?}，备份 {}，目标暂存 {}",restore,backup.display(),stage.display()));
    }
    Ok(Transfer{from:from.to_path_buf(),to,backup:Some(backup),items})
}
pub fn move_selected(cache_path:&Path,history:&Path,root:Option<PathBuf>,pending:Vec<Folder>,mut paths:Vec<PathBuf>,dest:PathBuf,force_copy:bool)->Event{
    let result=(||->Result<_,String>{
        let mut cache=Cache::load(cache_path)?;
        let dest=fs::canonicalize(dest).map_err(|e|e.to_string())?;
        paths.sort_by_key(|p|p.components().count());
        let mut unique_paths:Vec<PathBuf>=vec![];
        for p in paths{if !unique_paths.iter().any(|v|p.starts_with(v)){unique_paths.push(p);}}
        let mut moves=vec![];let mut updated=vec![];let mut errors=vec![];
        for from in unique_paths{
            if root.as_ref().is_some_and(|r|r==&from || r.starts_with(&from)){errors.push("不能移动工作目录或它的上级".into());continue;}
            if !pending.iter().any(|f|f.path==from)&&!cache.reviews.contains_key(&from){errors.push(format!("{} 不在管理列表",from.display()));continue;}
            let before=cache.clone();
            let mut current:Vec<_>=pending.iter().filter(|f|f.path.starts_with(&from)).cloned().collect();
            let m=match transfer(&from,&dest,force_copy){Ok(m)=>m,Err(e)=>{errors.push(format!("{}: {e}",from.display()));continue;}};
            cache.remap(&[(from.clone(),m.to.clone())]);
            for f in &mut current{
                scan::remap_folder(f,&from,&m.to);
                if let Some(r)=&root{
                    // Outside-root pending results retain their original owning root.
                    if !f.path.starts_with(r){cache.tracked.insert(f.path.clone(),r.clone());}else{cache.tracked.remove(&f.path);}
                    cache.restored.insert(f.path.clone(),Review{kind:ReviewKind::Marked,root:r.clone(),folder:f.clone(),signature:f.snapshot.as_ref().and_then(|s|scan::signature(s)),engine:ENGINE.into(),members:vec![]});
                }
            }
            for (p,r) in &cache.restored{
                if !p.starts_with(&r.root){cache.tracked.insert(p.clone(),r.root.clone());}
            }
            if let Err(e)=cache.save(cache_path){
                cache=before;errors.push(format!("保存移动记录失败: {e}"));
                if let Err(e)=m.rollback(){errors.push(format!("回滚: {e}"));}
                continue;
            }
            errors.extend(persistence::remap_history(history,&[(from.clone(),m.to.clone())]));
            if let Err(e)=m.finish(){errors.push(format!("目标已校验且已登记；源备份清理失败，请检查 {}: {e}",m.backup.as_deref().unwrap_or(&from).display()));}
            moves.push((from,m.to));updated.extend(current);
        }
        Ok((moves,updated,errors))
    })();
    let (moves,updated,errors)=result.unwrap_or_else(|e|(vec![],vec![],vec![e]));
    Event::Moved{moves,updated,errors}
}
