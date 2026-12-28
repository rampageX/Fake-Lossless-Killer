use crate::{persistence::{self,Cache,Review,ReviewKind,ENGINE},scan::{self,Folder,Options,Event}};
use std::{path::{Path,PathBuf},fs};

fn record(kind:ReviewKind,root:&Path,folder:Folder,sig:Option<String>)->Review{
    Review{kind,root:root.to_path_buf(),folder,signature:sig,engine:ENGINE.into(),members:vec![]}
}
// Incorporate reports from the previous version without changing audio or history.
pub fn import_list(cache:&mut Cache,root:&Path,folders:&[Folder]){
    for f in folders {
        if cache.group_marked(&f.path) || cache.reviews.values().any(|r|r.members.iter().any(|m|m.folder.path==f.path)){continue;}
        let kind=if f.path!=root && scan::is_marked(&f.path){ReviewKind::Marked}
            else if cache.false_positives.contains_key(&f.path){ReviewKind::FalsePositive}
            else {continue};
        if cache.reviews.get(&f.path).is_some_and(|r|r.folder.checked>0){continue;}
        let sig=if kind==ReviewKind::Marked{scan::live_signature(scan::scope(root,&f.path),&f.path).ok()}
            else{cache.false_positives.get(&f.path).cloned()};
        if kind==ReviewKind::Marked{if sig.is_none(){continue;}cache.false_positives.remove(&f.path);}
        cache.reviews.insert(f.path.clone(),record(kind,root,f.clone(),sig));
    }
}
pub fn catalog(path:&Path,history:&Path,opts:Options)->Result<Vec<Review>,String>{
    let mut c=Cache::load(path)?;
    let before=c.reviews.len();
    let catalog=persistence::history_catalog(history)?;
    for row in catalog.rows {
        if let Ok(list)=persistence::load_history(history,&row.path){import_list(&mut c,&list.root,&list.folders);}
    }
    // Old test versions persisted renamed cache keys even without a saved report.
    for (p,marker) in c.entries.clone(){
        if !scan::is_marked(&p) || c.reviews.contains_key(&p){continue;}
        let root=p.parent().unwrap_or(&p).to_path_buf();
        if scan::live_signature(&root,&p).is_err(){continue;}
        let folder=scan::review_folder(&p,opts);
        c.reviews.insert(p.clone(),record(ReviewKind::Marked,&root,folder,Some(marker.signature)));
        c.false_positives.remove(&p);
    }
    for (p,sig) in c.false_positives.clone(){
        if c.reviews.contains_key(&p){continue;}
        let root=p.parent().unwrap_or(&p).to_path_buf();
        let folder=if scan::live_signature(&root,&p).is_ok(){scan::review_folder(&p,opts)}
            else{Folder{path:p.clone(),rows:vec![],snapshot:None,quick:opts.quick,fake:0,checked:0,matches:true,options:opts}};
        let kind=if scan::is_marked(&p){c.false_positives.remove(&p);ReviewKind::Marked}else{ReviewKind::FalsePositive};
        c.reviews.insert(p.clone(),record(kind,&root,folder,Some(sig)));
    }
    // Upgrade legacy records, including ones enriched by saved history.
    if c.reviews.len()!=before || !c.reviews.is_empty(){c.save(path)?;}
    Ok(c.reviews.into_values().collect())
}
pub fn apply(path:&Path,history:&Path,root:&Path,mut folders:Vec<Folder>,kind:ReviewKind)->Event{
    let result=(||->Result<_,String>{
        let mut c=Cache::load(path)?;
        let mut moves=vec![];let mut removed=vec![];let mut errors=vec![];
        folders.sort_by_key(|f|std::cmp::Reverse(f.path.components().count()));
        for mut f in folders {
            let p=f.path.clone();
            if c.reviews.contains_key(&p) || c.false_positives.contains_key(&p) || (kind==ReviewKind::FalsePositive && scan::is_marked(&p)){
                errors.push(format!("{}: 已人工处理，请先重置",p.display()));continue;
            }
            let sig=match scan::confirm_false_positive(scan::scope(root,&p),&f){Ok(sig)=>sig,Err(e)=>{errors.push(format!("{}: {e}",p.display()));continue;}};
            if kind==ReviewKind::Marked {
                match scan::mark_folder(scan::scope(root,&p),&f){
                    Ok(Some(to))=>{
                        c.remap(&[(p.clone(),to.clone())]);
                        scan::remap_folder(&mut f,&p,&to);
                        moves.push((p.clone(),to));
                    }
                    Ok(None)=>{},
                    Err(e)=>{errors.push(format!("{}: {e}",p.display()));continue;}
                }
            }else{c.false_positives.insert(p.clone(),sig.clone());}
            c.entries.remove(&f.path);c.restored.remove(&f.path);c.tracked.remove(&f.path);
            c.reviews.insert(f.path.clone(),record(kind,root,f,Some(sig)));
            removed.push(p);
        }
        if !removed.is_empty(){
            if let Err(e)=c.save(path){
                errors.push(format!("保存人工记录失败: {e}"));
                rollback(&moves,&mut errors);
                return Ok((vec![],vec![],errors));
            }
            errors.extend(persistence::remap_history(history,&moves));
        }
        Ok((moves,removed,errors))
    })();
    let (moves,removed,errors)=result.unwrap_or_else(|e|(vec![],vec![],vec![e]));
    Event::Reviewed{moves,removed,restored:vec![],recheck:0,errors,reset:false}
}
fn rollback(moves:&[(PathBuf,PathBuf)],errors:&mut Vec<String>){
    for (from,to) in moves.iter().rev(){
        if fs::symlink_metadata(from).is_ok(){errors.push(format!("回滚冲突: {}",from.display()));continue;}
        if let Err(e)=fs::rename(to,from){errors.push(format!("回滚失败 {} → {}: {e}",to.display(),from.display()));}
    }
}
pub fn reset(path:&Path,history:&Path,mut selected:Vec<PathBuf>)->Event{
    let result=(||->Result<_,String>{
        let mut c=Cache::load(path)?;
        let mut moves=vec![];let mut removed=vec![];let mut restored:Vec<Review>=vec![];
        let mut recheck=0;let mut errors=vec![];
        selected.sort_by_key(|p|std::cmp::Reverse(p.components().count()));
        for p in selected {
            let Some(mut r)=c.reviews.get(&p).cloned() else{errors.push(format!("{}: 记录不存在",p.display()));continue;};
            let sig=scan::live_signature(scan::scope(&r.root,&p),&p).ok();
            let valid=sig.is_some() && sig==r.signature && r.engine==ENGINE && r.folder.checked>0 &&
                r.folder.snapshot.as_ref().and_then(|s|scan::signature(s))==sig;
            if r.kind==ReviewKind::Marked{
                match scan::reset_mark(scan::scope(&r.root,&p),&p){
                    Ok(to)=>{
                        c.remap(&[(p.clone(),to.clone())]);
                        r.remap(&p,&to);
                        for other in &mut restored{
                            other.remap(&p,&to);
                        }
                        moves.push((p.clone(),to));
                    }
                    Err(e)=>{errors.push(format!("{}: {e}",p.display()));continue;}
                }
            }
            let new=r.folder.path.clone();
            c.reviews.remove(&new);c.false_positives.remove(&new);c.entries.remove(&new);c.restored.remove(&new);
            if !r.members.is_empty(){
                for m in r.members{
                    let sig=scan::live_signature(scan::scope(&r.root,&m.folder.path),&m.folder.path).ok();
                    let key=m.folder.path.clone();
                    c.entries.remove(&key);c.restored.remove(&key);c.false_positives.remove(&key);
                    if !key.starts_with(&r.root){c.tracked.insert(key.clone(),r.root.clone());}
                    if m.folder.checked>0 && sig.is_some() && sig==m.signature && m.folder.snapshot.as_ref().and_then(|s|scan::signature(s))==sig && r.engine==ENGINE{
                        let row=record(r.kind,&r.root,m.folder,sig);
                        c.restored.insert(key,row.clone());restored.push(row);
                    }else{recheck+=1;}
                }
            }else if valid{
                if !new.starts_with(&r.root){c.tracked.insert(new.clone(),r.root.clone());}
                // A renamed descendant can invalidate a parent's deletion snapshot; never restore the latter as safe.
                c.restored.insert(new,r.clone());restored.push(r);
            }else{if !new.starts_with(&r.root){c.tracked.insert(new.clone(),r.root.clone());}recheck+=1;}
            removed.push(p);
        }
        if !removed.is_empty(){
            if let Err(e)=c.save(path){
                errors.push(format!("保存重置记录失败: {e}"));rollback(&moves,&mut errors);
                return Ok((vec![],vec![],vec![],0,errors));
            }
            errors.extend(persistence::remap_history(history,&moves));
        }
        Ok((moves,removed,restored,recheck,errors))
    })();
    let (moves,removed,restored,recheck,errors)=result.unwrap_or_else(|e|(vec![],vec![],vec![],0,vec![e]));
    Event::Reviewed{moves,removed,restored,recheck,errors,reset:true}
}

#[derive(Clone)]
pub struct ParentPlan{
    pub root:PathBuf,
    pub kind:ReviewKind,
    pub groups:Vec<Review>,
    pub other:usize,
}
pub fn parent_targets(root:&Path,selected:impl IntoIterator<Item=PathBuf>)->Vec<PathBuf>{
    let mut paths:Vec<_>=selected.into_iter().filter_map(|p|p.parent().map(Path::to_path_buf))
        .filter(|p|p!=root && p.starts_with(root)).collect();
    paths.sort_by_key(|p|p.components().count());
    let mut out:Vec<PathBuf>=vec![];
    for p in paths{if !out.iter().any(|v|p.starts_with(v)){out.push(p);}}
    out
}
fn collect_members(root:&Path,parent:&Path,opts:Options,pending:&std::collections::BTreeMap<PathBuf,Folder>)->Result<Vec<persistence::GroupMember>,String>{
    if parent==root || !parent.starts_with(root){return Err("父目录不能是工作目录或在其范围外".into());}
    let mut stack=vec![parent.to_path_buf()];let mut out=vec![];
    while let Some(p)=stack.pop(){
        let meta=fs::symlink_metadata(&p).map_err(|e|e.to_string())?;
        if !meta.is_dir() || scan::reparse(&meta) || fs::canonicalize(&p).ok().as_ref()!=Some(&p){return Err(format!("不安全的目录 {}",p.display()));}
        let (rows,stamps,children)=scan::list(&p).map_err(|e|e.to_string())?;
        stack.extend(children);
        if rows.is_empty(){continue;}
        let sig=scan::signature(&stamps).ok_or("音频修改时间不可用")?;
        let folder=if let Some(f)=pending.get(&p).filter(|f|f.snapshot.as_ref().and_then(|s|scan::signature(s)).as_ref()==Some(&sig)){f.clone()}
            else{Folder{path:p.clone(),rows,snapshot:None,quick:opts.quick,fake:0,checked:0,matches:true,options:opts}};
        out.push(persistence::GroupMember{folder,signature:Some(sig)});
    }
    out.sort_by(|a,b|a.folder.path.cmp(&b.folder.path));
    if out.is_empty(){return Err("父目录下没有音频".into());}
    Ok(out)
}
pub fn plan_parent(cache_path:&Path,root:&Path,targets:Vec<PathBuf>,pending:std::collections::BTreeMap<PathBuf,Folder>,kind:ReviewKind,opts:Options)->Result<ParentPlan,String>{
    let c=Cache::load(cache_path)?;
    let mut groups=vec![];let mut other=0;
    for p in targets{
        if c.reviews.keys().chain(c.false_positives.keys()).any(|k|k.starts_with(&p)||p.starts_with(k)){
            return Err(format!("{} 内或上级已有人工记录，请先重置后再合并",p.display()));
        }
        if scan::is_marked(&p){return Err("父目录已经有骷髅前缀".into());}
        let members=collect_members(root,&p,opts,&pending)?;
        if members.iter().any(|m|scan::is_marked(&m.folder.path)){return Err("子目录已有骷髅前缀，请先重置".into());}
        other+=members.iter().filter(|m|m.folder.checked==0).count();
        let mut group=record(kind,root,Folder{path:p,rows:vec![],snapshot:None,quick:opts.quick,fake:0,checked:0,matches:true,options:opts},None);
        group.members=members;groups.push(group);
    }
    if groups.is_empty(){return Err("没有符合条件的父目录".into());}
    Ok(ParentPlan{root:root.to_path_buf(),kind,groups,other})
}
pub fn apply_parent(path:&Path,history:&Path,plan:ParentPlan)->Event{
    let result=(||->Result<_,String>{
        let mut c=Cache::load(path)?;
        let mut moves=vec![];let mut removed=vec![];let mut errors=vec![];
        for mut r in plan.groups{
            let p=r.folder.path.clone();
            if c.reviews.keys().chain(c.false_positives.keys()).any(|k|k.starts_with(&p)||p.starts_with(k)){
                errors.push(format!("{} 已有人工记录",p.display()));continue;
            }
            let current=collect_members(&plan.root,&p,r.folder.options,&std::collections::BTreeMap::new());
            let expected:Vec<_>=r.members.iter().map(|m|(&m.folder.path,&m.signature)).collect();
            if !current.as_ref().is_ok_and(|v|v.iter().map(|m|(&m.folder.path,&m.signature)).eq(expected.iter().copied())){
                errors.push(format!("{} 在确认期间发生变化，请重新操作",p.display()));continue;
            }
            let old:Vec<_>=r.members.iter().map(|m|m.folder.path.clone()).collect();
            if plan.kind==ReviewKind::Marked{
                match scan::mark_folder(&plan.root,&r.folder){
                    Ok(Some(to))=>{c.remap(&[(p.clone(),to.clone())]);r.remap(&p,&to);moves.push((p,to));}
                    Ok(None)=>{errors.push("父目录已标记".into());continue;}
                    Err(e)=>{errors.push(e);continue;}
                }
            }
            for m in &r.members{let p=&m.folder.path;c.entries.remove(p);c.restored.remove(p);c.tracked.remove(p);}
            c.reviews.insert(r.folder.path.clone(),r);
            removed.extend(old);
        }
        if !removed.is_empty(){
            if let Err(e)=c.save(path){errors.push(format!("保存父目录记录失败: {e}"));rollback(&moves,&mut errors);return Ok((vec![],vec![],errors));}
            errors.extend(persistence::remap_history(history,&moves));
        }
        Ok((moves,removed,errors))
    })();
    let (moves,removed,errors)=result.unwrap_or_else(|e|(vec![],vec![],vec![e]));
    Event::Reviewed{moves,removed,restored:vec![],recheck:0,errors,reset:false}
}
