use crate::{persistence::{self,Cache,Review,ReviewKind,ENGINE},scan::{self,Folder,Options,Event}};
use std::{path::{Path,PathBuf},fs};

fn record(kind:ReviewKind,root:&Path,folder:Folder,sig:Option<String>)->Review{
    Review{kind,root:root.to_path_buf(),folder,signature:sig,engine:ENGINE.into()}
}
// Incorporate reports from the previous version without changing audio or history.
pub fn import_list(cache:&mut Cache,root:&Path,folders:&[Folder]){
    for f in folders {
        let kind=if f.path!=root && scan::is_marked(&f.path){ReviewKind::Marked}
            else if cache.false_positives.contains_key(&f.path){ReviewKind::FalsePositive}
            else {continue};
        if cache.reviews.get(&f.path).is_some_and(|r|r.folder.checked>0){continue;}
        let sig=if kind==ReviewKind::Marked{scan::live_signature(root,&f.path).ok()}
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
            let sig=match scan::confirm_false_positive(root,&f){Ok(sig)=>sig,Err(e)=>{errors.push(format!("{}: {e}",p.display()));continue;}};
            if kind==ReviewKind::Marked {
                match scan::mark_folder(root,&f){
                    Ok(Some(to))=>{
                        c.remap(&[(p.clone(),to.clone())]);
                        scan::remap_folder(&mut f,&p,&to);
                        moves.push((p.clone(),to));
                    }
                    Ok(None)=>{},
                    Err(e)=>{errors.push(format!("{}: {e}",p.display()));continue;}
                }
            }else{c.false_positives.insert(p.clone(),sig.clone());}
            c.entries.remove(&f.path);c.restored.remove(&f.path);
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
            let sig=scan::live_signature(&r.root,&p).ok();
            let valid=sig.is_some() && sig==r.signature && r.engine==ENGINE && r.folder.checked>0 &&
                r.folder.snapshot.as_ref().and_then(|s|scan::signature(s))==sig;
            if r.kind==ReviewKind::Marked{
                match scan::reset_mark(&r.root,&p){
                    Ok(to)=>{
                        c.remap(&[(p.clone(),to.clone())]);
                        scan::remap_folder(&mut r.folder,&p,&to);
                        for other in &mut restored{
                            other.root=scan::remap_path(&other.root,&p,&to);
                            scan::remap_folder(&mut other.folder,&p,&to);
                        }
                        moves.push((p.clone(),to));
                    }
                    Err(e)=>{errors.push(format!("{}: {e}",p.display()));continue;}
                }
            }
            let new=r.folder.path.clone();
            c.reviews.remove(&new);c.false_positives.remove(&new);c.entries.remove(&new);c.restored.remove(&new);
            if valid{
                // A renamed descendant can invalidate a parent's deletion snapshot; never restore the latter as safe.
                c.restored.insert(new,r.clone());restored.push(r);
            }else{recheck+=1;}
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
