#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod scan;
mod storage;
mod persistence;
mod review;
mod moves;
use persistence::{Review,ReviewKind};

use eframe::egui;
use lossless_checker::Finding;
use scan::{Event, Folder, Options};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, BTreeSet}, fs, path::{Path, PathBuf}, process::Command, sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver}}, time::Duration};

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Config {
    root: String, spek: String, quick: bool, samples: usize, threshold: u32,
    narrowed: bool, upsampled: bool, auto: bool, jobs: usize,
    bypass_cache: bool,
    width: f32, height: f32,
}
impl Default for Config {
    fn default() -> Self {
        Self { root: String::new(), spek: String::new(), quick: true, samples: 3, threshold: 80,
            narrowed: false, upsampled: false, auto: true, jobs: 2, bypass_cache: false, width: 1120.0, height: 760.0 }
    }
}
fn config_path() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.join("FakeLosslessKiller.json")))
        .unwrap_or_else(|| PathBuf::from("FakeLosslessKiller.json"))
}
fn load() -> Config { fs::read(config_path()).ok().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default() }
fn friendly(p: &Path) -> String {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") { format!(r"\\{rest}") }
    else { s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned() }
}
fn finding(f: Finding) -> &'static str {
    match f {
        Finding::Clean => "无告警", Finding::Narrowed => "高频收窄", Finding::Suspect => "高度可疑",
        Finding::Upsampled => "疑似升频", Finding::DsdPass => "DSD 通过", Finding::DsdSuspicious => "DSD 可疑",
        Finding::KnownLossy => "已知有损", Finding::Unknown => "证据不足", Finding::Error => "解码失败",
    }
}
fn size(bytes: u64) -> String {
    if bytes >= 1<<30 { format!("{:.2} GiB", bytes as f64 / (1u64<<30) as f64) }
    else { format!("{:.1} MiB", bytes as f64 / (1u64<<20) as f64) }
}
#[derive(Clone,Copy,PartialEq,Eq)]
enum Page { Current, History, Marked, FalsePositive }
struct App {
    cfg: Config, root: Option<PathBuf>,
    results: BTreeMap<PathBuf, Folder>, selected: BTreeSet<PathBuf>, expanded: BTreeSet<PathBuf>,
    rx: Option<Receiver<Event>>, cancel: Arc<AtomicBool>, busy: bool, deleting: bool,
    total: usize, done: usize, dirs: usize, cached: usize, marked: usize, missing_cached: BTreeMap<PathBuf,persistence::Marker>, scanning: bool, status: String, disk: String, errors: Vec<String>, show_errors: bool,
    confirm: bool, confirm_mark: bool, confirm_false: bool, permanent: bool, typed: String,
    pending_list_delete: Option<persistence::HistoryRow>, confirm_clear: bool,
    page: Page, reviews:Vec<Review>, review_selected:BTreeSet<PathBuf>, review_expanded:BTreeSet<PathBuf>, confirm_reset:bool,parent_plan:Option<review::ParentPlan>,pending_move:Option<(Vec<PathBuf>,PathBuf)>, history: Vec<persistence::HistoryRow>, history_errors: Vec<String>, history_edit: Option<persistence::HistoryRow>,
}
impl App {
    fn new(cc: &eframe::CreationContext<'_>, cfg: Config) -> Self {
        let ctx = &cc.egui_ctx;
        ctx.set_visuals(egui::Visuals::dark());
        let mut fonts = egui::FontDefinitions::default();
        if let Some(data) = [r"C:\Windows\Fonts\msyh.ttc", r"C:\Windows\Fonts\msyh.ttf", r"C:\Windows\Fonts\simhei.ttf"]
            .iter().find_map(|path| fs::read(path).ok()) {
            fonts.font_data.insert("cjk".to_owned(), egui::FontData::from_owned(data).into());
            fonts.families.entry(egui::FontFamily::Proportional).or_default().push("cjk".to_owned());
            fonts.families.entry(egui::FontFamily::Monospace).or_default().push("cjk".to_owned());
        }
        if let Ok(data)=fs::read(r"C:\Windows\Fonts\seguisym.ttf"){
            fonts.font_data.insert("symbols".to_owned(),egui::FontData::from_owned(data).into());
            fonts.families.entry(egui::FontFamily::Proportional).or_default().push("symbols".to_owned());
        }
        ctx.set_fonts(fonts);
        Self { cfg, root: None, results: BTreeMap::new(), selected: BTreeSet::new(), expanded: BTreeSet::new(),
            rx: None, cancel: Arc::new(AtomicBool::new(false)), busy: false, deleting: false, total: 0, done: 0, dirs: 0, cached: 0, marked: 0, missing_cached: BTreeMap::new(), scanning: false,
            status: "请选择工作目录".into(), disk: "待识别".into(), errors: vec![], show_errors: false,
            confirm: false, confirm_mark: false, confirm_false: false, permanent: false, typed: String::new(), pending_list_delete: None, confirm_clear: false, page:Page::Current,reviews:vec![],review_selected:BTreeSet::new(),review_expanded:BTreeSet::new(),confirm_reset:false,parent_plan:None,pending_move:None, history:vec![],history_errors:vec![],history_edit:None }
    }
    fn options(&self, full: bool) -> Options {
        Options { quick: self.cfg.quick && !full, samples: self.cfg.samples.clamp(1,1000),
            threshold: self.cfg.threshold.clamp(1,100), narrowed: self.cfg.narrowed,
            upsampled: self.cfg.upsampled, jobs: self.cfg.jobs.clamp(1,32) }
    }
    fn start(&mut self, only: Option<PathBuf>) {
        if self.busy || self.cfg.root.trim().is_empty() { return; }
        let root = if only.is_some() {
            let Some(root)=self.root.clone() else { return }; root
        } else { PathBuf::from(self.cfg.root.trim()) };
        self.selected.clear();
        self.total=0; self.done=0; self.dirs=0; self.cached=0; self.marked=0; if only.is_none(){self.missing_cached.clear();} self.busy=true; self.scanning=true; self.deleting=false; self.confirm=false;
        self.errors.clear(); self.status="正在识别磁盘、枚举音频文件…".into();
        self.cancel=Arc::new(AtomicBool::new(false));
        let cancel=self.cancel.clone();
        let opts=self.options(only.is_some());
        let auto=self.cfg.auto;
        let bypass=self.cfg.bypass_cache;
        let cache_path=persistence::beside_exe("FLK.cache.json");
        let (tx,rx)=mpsc::channel();
        self.rx=Some(rx);
        std::thread::spawn(move || {
            let result=std::panic::catch_unwind(|| scan::run(root,only,opts,auto,&cancel,&tx,Some(&cache_path),bypass));
            let errors=match result { Ok(Ok(e))=>e, Ok(Err(e))=>vec![e], Err(_)=>vec!["扫描线程异常终止".into()] };
            let _=tx.send(Event::Done { cancelled:cancel.load(Ordering::Relaxed),errors });
        });
    }
    fn collect(&mut self) {
        for _ in 0..1500 {
            let event=match self.rx.as_ref().map(|r|r.try_recv()) {
                Some(Ok(e))=>e,
                Some(Err(mpsc::TryRecvError::Disconnected))=>{
                    if self.busy { self.busy=false; self.scanning=false; self.deleting=false; self.status="后台任务意外中断".into(); }
                    self.rx=None; break;
                }
                _=>break,
            };
            match event {
                Event::Storage(disk,jobs)=>self.disk=format!("{disk} · {jobs} 线程"),
                Event::Plan {root,dirs,files,cached}=>{
                    if self.root.as_ref() != Some(&root) {
                        self.results.clear(); self.expanded.clear(); self.selected.clear();
                    }
                    self.root=Some(root);self.dirs=dirs;self.total=files;self.cached=cached;self.status="分析中…".into();
                }
                Event::Cached {path,marker}=>{
                    if marker.matched {
                        let matching = self.results.get(&path).is_some_and(|f|
                            persistence::Rule::from(f.options) == marker.rule
                            && f.snapshot.as_ref().and_then(|s|scan::signature(s)).as_ref() == Some(&marker.signature));
                        if !matching {
                            self.missing_cached.insert(path.clone(),marker);
                            if let Some(f)=self.results.get_mut(&path) { f.snapshot=None; }
                        }
                    } else { self.remove_result(&path); }
                }
                Event::Cleared(path)=>self.remove_result(&path),
                Event::Progress=>self.done+=1,
                Event::Marked=>self.marked+=1,
                Event::Folder(f)=>{
                    self.missing_cached.remove(&f.path);
                    if f.matches {self.results.insert(f.path.clone(),f);}
                    else {self.remove_result(&f.path);}
                }
                Event::Done {cancelled,errors}=>{
                    self.busy=false; self.scanning=false; self.errors=errors;
                    self.status=if cancelled {if self.errors.is_empty(){"已停止（已保存完成目录缓存）".into()}else{"已停止，存在错误".into()}} else if self.errors.is_empty() {"分析完成".into()} else {"分析结束，存在错误".into()};
                    self.rx=None; break;
                }
                Event::Deleted {removed,errors}=>{
                    let count=removed.len();
                    for p in removed {self.remove_result(&p);}
                    self.selected.clear(); self.errors=errors;
                    self.status=format!("已删除 {count} 个目录，失败 {}",self.errors.len());
                    self.busy=false; self.deleting=false; self.rx=None; break;
                }
                Event::ParentPlanned {result}=>{
                    match result{Ok(plan)=>{self.parent_plan=Some(plan);self.status="请确认父目录操作范围".into();},Err(e)=>{self.errors=vec![e];self.status="父目录操作不可用".into();}}
                    self.busy=false;self.rx=None;break;
                }
                Event::Moved {moves,updated,errors}=>{
                    let count=moves.len();
                    for (from,to) in &moves{
                        for (_,mut f) in std::mem::take(&mut self.results){scan::remap_folder(&mut f,from,to);self.results.insert(f.path.clone(),f);}
                        for r in &mut self.reviews{r.remap(from,to);}
                        self.expanded=std::mem::take(&mut self.expanded).into_iter().map(|p|scan::remap_path(&p,from,to)).collect();
                        self.review_expanded=std::mem::take(&mut self.review_expanded).into_iter().map(|p|scan::remap_path(&p,from,to)).collect();
                        self.missing_cached=std::mem::take(&mut self.missing_cached).into_iter().map(|(p,m)|(scan::remap_path(&p,from,to),m)).collect();
                    }
                    for f in updated{self.results.insert(f.path.clone(),f);}
                    self.selected.clear();self.review_selected.clear();self.errors=errors;self.status=format!("已移动 {count} 个目录 · 错误 {}",self.errors.len());
                    self.busy=false;self.rx=None;break;
                }
                Event::ReviewsLoaded {result}=>{
                    match result{
                        Ok(rows)=>{self.reviews=rows;self.review_selected.clear();self.status="人工处理记录已载入".into();self.errors.clear();}
                        Err(e)=>{self.errors=vec![e];self.status="载入人工处理记录失败".into();}
                    }
                    self.busy=false;self.rx=None;break;
                }
                Event::Reviewed {moves,removed,restored,recheck,errors,reset}=>{
                    let count=removed.len();
                    for p in &removed {self.remove_result(p);}
                    for (from,to) in &moves {
                        if let Some(root)=self.root.as_mut(){
                            let old=root.clone();*root=scan::remap_path(&old,from,to);
                            if *root!=old{self.cfg.root=friendly(root);}
                        }
                        for (_,mut f) in std::mem::take(&mut self.results){
                            scan::remap_folder(&mut f,from,to);
                            self.results.insert(f.path.clone(),f);
                        }
                        self.expanded=std::mem::take(&mut self.expanded).into_iter().map(|p|scan::remap_path(&p,from,to)).collect();
                        self.missing_cached=std::mem::take(&mut self.missing_cached).into_iter().map(|(p,m)|(scan::remap_path(&p,from,to),m)).collect();
                    }
                    self.reviews.retain(|r|!removed.contains(&r.folder.path));
                    for (from,to) in &moves{
                        for r in &mut self.reviews{
                            r.remap(from,to);
                        }
                    }
                    let mut queued=0;
                    if reset{
                        if self.root.is_none(){
                            if let Some(first)=restored.first(){self.root=Some(first.root.clone());self.cfg.root=friendly(&first.root);}
                        }
                        for r in restored{
                            if self.root.as_ref().is_some_and(|root|r.root==*root || r.folder.path.starts_with(root)){
                                self.results.insert(r.folder.path.clone(),r.folder);
                            }else{queued+=1;}
                        }
                    }
                    self.selected.clear();self.review_selected.clear();self.errors=errors;
                    self.status=if reset{format!("已重置 {count} 个 · 需重扫 {recheck} · 其他工作目录待恢复 {queued} · 错误 {}",self.errors.len())}else{format!("已处理 {count} 个目录 · 错误 {}",self.errors.len())};
                    self.busy=false;self.deleting=false;self.rx=None;break;
                }
                Event::ListLoaded {result,merge,suppressed}=>{
                    match result.and_then(|list| {self.apply_list(list,merge)?;let count=suppressed.len();for p in suppressed{self.remove_result(&p);}if count>0{self.status.push_str(&format!(" · 已排除人工处理 {count} 个"));}Ok(())}) {Ok(())=>self.page=Page::Current,Err(e)=>self.status=format!("载入列表失败: {e}")}
                    self.busy=false;self.rx=None;break;
                }
                Event::HistoryUpdated {result,message}=>{
                    match result {
                        Ok(catalog)=>{
                            self.history=catalog.rows;
                            self.history_errors=catalog.errors;
                            self.status=message;
                        }
                        Err(e)=>{self.status=format!("历史列表操作失败: {e}");}
                    }
                    self.busy=false;self.rx=None;break;
                }
            }
        }
    }
    fn remove_result(&mut self, path: &Path) {
        self.results.remove(path); self.selected.remove(path); self.expanded.remove(path); self.missing_cached.remove(path);
    }
    fn apply_list(&mut self, list: persistence::ResultList, merge: bool) -> Result<(),String> {
        if merge && self.root.as_ref().is_some_and(|root| root != &list.root) {
            return Err("只能合并同一工作目录的列表".into());
        }
        let count=list.folders.len();
        if !merge {
            self.results.clear();self.expanded.clear();
            if self.root.as_ref()!=Some(&list.root) {self.missing_cached.clear();}
        }
        self.selected.clear();
        self.cfg.root=friendly(&list.root);
        self.root=Some(list.root);
        persistence::merge_results(&mut self.results,list.folders);
        // Reviewable historical entries without current snapshots remain explicitly unverified.
        self.missing_cached.retain(|p,marker| !self.results.get(p).is_some_and(|f|
            persistence::Rule::from(f.options)==marker.rule
            && f.snapshot.as_ref().and_then(|s|scan::signature(s)).as_ref()==Some(&marker.signature)));
        for p in self.missing_cached.keys() {
            if let Some(f)=self.results.get_mut(p){f.snapshot=None;}
        }
        self.status=format!("{}列表: {} 个目录，当前 {} 个",if merge{"合并"}else{"载入"},count,self.results.len());
        Ok(())
    }
    fn list_job(&mut self, job: impl FnOnce()->Event + Send + 'static) {
        self.busy=true;self.scanning=false;self.deleting=false;
        self.status="正在处理结果列表…".into();
        let (tx,rx)=mpsc::channel();self.rx=Some(rx);
        std::thread::spawn(move||{let _=tx.send(job());});
    }
    fn history_job(&mut self, work: impl FnOnce(&Path)->Result<String,String> + Send + 'static){
        self.list_job(move||{
            let dir=persistence::history_dir();
            match work(&dir){
                Ok(message)=>Event::HistoryUpdated{result:persistence::history_catalog(&dir),message},
                Err(e)=>Event::HistoryUpdated{result:Err(e),message:String::new()},
            }
        });
    }
    fn refresh_history(&mut self) {
        self.history_job(|_|Ok("历史分析列表已载入".into()));
    }
    fn save_list(&mut self) {
        let Some(root)=self.root.clone() else {return;};
        let list=persistence::ResultList::new(root,self.results.values().cloned().collect());
        self.history_job(move|dir|persistence::save_history(dir,list).map(|_|"已保存到历史分析列表".into()));
    }
    fn load_list(&mut self, path: PathBuf, merge: bool) {
        self.list_job(move||{
            let mut suppressed=vec![];
            let result=persistence::load_history(&persistence::history_dir(),&path).and_then(|mut list|{
                let path=persistence::beside_exe("FLK.cache.json");
                let mut cache=persistence::Cache::load(&path)?;
                review::import_list(&mut cache,&list.root,&list.folders);
                // A confirmed false positive with changed audio becomes pending again.
                for f in &list.folders {
                    if let Some(sig)=cache.false_positives.get(&f.path){
                        if scan::live_signature(scan::scope(&list.root,&f.path),&f.path).is_ok_and(|live|&live!=sig){
                            cache.false_positives.remove(&f.path);cache.reviews.remove(&f.path);cache.entries.remove(&f.path);
                        }
                    }
                }
                // A changed group member is no longer covered by its previous confirmation.
                for f in &list.folders{
                    if !cache.reviews.values().any(|r|r.kind==ReviewKind::FalsePositive && r.members.iter().any(|m|m.folder.path==f.path)){continue;}
                    let sig=scan::live_signature(scan::scope(&list.root,&f.path),&f.path).ok();
                    if sig.is_some() && !cache.group_false(&f.path,sig.as_ref()){cache.invalidate_group_member(&f.path);}
                }
                suppressed=cache.suppress_confirmed(&mut list);
                for f in &list.folders{
                    if !f.path.starts_with(&list.root){
                        cache.tracked.insert(f.path.clone(),list.root.clone());
                        if f.snapshot.is_some(){
                            cache.restored.insert(f.path.clone(),Review{kind:ReviewKind::Marked,root:list.root.clone(),folder:f.clone(),signature:f.snapshot.as_ref().and_then(|s|scan::signature(s)),engine:persistence::ENGINE.into(),members:vec![]});
                        }
                    }
                }
                let mut seen:BTreeSet<_>=list.folders.iter().map(|f|f.path.clone()).collect();
                for r in cache.restored.values(){
                    if (r.root==list.root || r.folder.path.starts_with(&list.root)) && r.engine==persistence::ENGINE && !seen.contains(&r.folder.path)
                        && scan::live_signature(scan::scope(&list.root,&r.folder.path),&r.folder.path).ok().is_some_and(|sig|Some(sig)==r.signature){
                        seen.insert(r.folder.path.clone());list.folders.push(r.folder.clone());
                    }
                }
                cache.save(&path)?;
                Ok(list)
            });
            Event::ListLoaded {result,merge,suppressed}
        });
    }
    fn history_ui(&mut self,ui:&mut egui::Ui){
        ui.horizontal(|ui|{
            ui.heading("历史分析列表");
            ui.weak(format!("{} 条",self.history.len()));
            if ui.add_enabled(!self.busy && self.history_edit.is_none() && self.pending_list_delete.is_none(),egui::Button::new("刷新")).clicked(){self.refresh_history();}
        });
        ui.separator();
        if self.history.is_empty(){ui.weak(if self.busy{"正在读取历史分析列表…"}else{"暂无历史分析记录"});return;}
        let enabled=!self.busy && self.history_edit.is_none() && self.pending_list_delete.is_none();
        let mut load=None;
        let mut edit=None;
        let mut delete=None;
        let width=ui.available_width();
        let name_width=((width-470.0)*0.45).max(100.0);
        let note_width=((width-470.0)*0.55).max(105.0);
        ui.horizontal(|ui|{
            ui.add_sized([name_width,22.0],egui::Label::new("列表名称"));
            ui.add_sized([150.0,22.0],egui::Label::new("保存时间"));
            ui.add_sized([note_width,22.0],egui::Label::new("注释"));
            ui.add_sized([65.0,22.0],egui::Label::new("结果数"));
            ui.label("操作");
        });
        ui.separator();
        egui::ScrollArea::vertical().auto_shrink([false,false]).show_rows(ui,30.0,self.history.len(),|ui,range|{
            for i in range {
                let r=&self.history[i];
                ui.horizontal(|ui|{
                    let label=ui.add_sized([name_width,24.0],egui::Label::new(egui::RichText::new(&r.name).color(egui::Color32::from_rgb(230,183,106))).truncate().sense(egui::Sense::click()));
                    if enabled && label.double_clicked(){load=Some((r.path.clone(),false));}
                    label.on_hover_text(format!("{}
{}",r.name,friendly(&r.root)));
                    ui.add_sized([150.0,24.0],egui::Label::new(&r.saved_at).truncate());
                    ui.add_sized([note_width,24.0],egui::Label::new(if r.note.is_empty(){"—"}else{&r.note}).truncate()).on_hover_text(&r.note);
                    ui.add_sized([65.0,24.0],egui::Label::new(format!("{} 个",r.count)));
                    if ui.add_enabled(enabled,egui::Button::new("载入").small()).clicked(){load=Some((r.path.clone(),false));}
                    if ui.add_enabled(enabled && self.root.as_ref().is_none_or(|root|root==&r.root),egui::Button::new("合并").small()).clicked(){load=Some((r.path.clone(),true));}
                    if ui.add_enabled(enabled,egui::Button::new("改名/注释").small()).clicked(){edit=Some(r.clone());}
                    if ui.add_enabled(enabled,egui::Button::new("删除").small()).clicked(){delete=Some(r.clone());}
                });
            }
        });
        if let Some((path,merge))=load{self.load_list(path,merge);}
        if let Some(row)=edit{self.history_edit=Some(row);}
        if let Some(row)=delete{self.pending_list_delete=Some(row);}
    }
    fn selected_deletable(&self)->Vec<PathBuf>{
        let Some(root)=self.root.as_ref() else{return vec![];};
        self.selected.iter().filter(|p|self.results.get(*p).is_some_and(|f|scan::deletable(scan::scope(root,&f.path),f))).cloned().collect()
    }
    fn refresh_reviews(&mut self){
        let opts=self.options(false);
        self.list_job(move||Event::ReviewsLoaded{result:review::catalog(&persistence::beside_exe("FLK.cache.json"),&persistence::history_dir(),opts)});
    }
    fn review_selected(&mut self,kind:ReviewKind){
        let Some(root)=self.root.clone() else{return;};
        let folders=self.selected.iter().filter_map(|p|self.results.get(p).cloned()).collect();
        self.confirm_false=false;self.confirm_mark=false;
        self.list_job(move||review::apply(&persistence::beside_exe("FLK.cache.json"),&persistence::history_dir(),&root,folders,kind));
    }
    fn reset_selected(&mut self){
        self.confirm_reset=false;
        let paths=self.review_selected.iter().cloned().collect();
        self.list_job(move||review::reset(&persistence::beside_exe("FLK.cache.json"),&persistence::history_dir(),paths));
    }
    fn plan_parent(&mut self,kind:ReviewKind){
        let Some(root)=self.root.clone() else{return;};
        let targets=review::parent_targets(&root,self.selected.iter().cloned());
        let pending=self.results.clone();let opts=self.options(false);
        self.list_job(move||Event::ParentPlanned{result:review::plan_parent(&persistence::beside_exe("FLK.cache.json"),&root,targets,pending,kind,opts)});
    }
    fn choose_move(&mut self){
        let paths:Vec<_>=if self.page==Page::Current{self.selected.iter().cloned().collect()}else{self.review_selected.iter().cloned().collect()};
        if paths.is_empty(){return;}
        if let Some(dest)=rfd::FileDialog::new().set_title("选择移动目标目录").pick_folder(){self.pending_move=Some((paths,dest));}
    }
    fn execute_move(&mut self){
        let Some((paths,dest))=self.pending_move.take() else{return;};
        let pending=self.results.values().cloned().collect();let root=self.root.clone();
        self.list_job(move||moves::move_selected(&persistence::beside_exe("FLK.cache.json"),&persistence::history_dir(),root,pending,paths,dest,false));
    }
    fn reviews_ui(&mut self,ui:&mut egui::Ui,action:&mut Option<Action>){
        let kind=if self.page==Page::Marked{ReviewKind::Marked}else{ReviewKind::FalsePositive};
        let records:Vec<_>=self.reviews.iter().filter(|r|r.kind==kind).collect();
        let enabled=!self.busy && self.parent_plan.is_none() && self.pending_move.is_none() && !self.confirm_reset;
        ui.horizontal(|ui|{
            ui.heading(if kind==ReviewKind::Marked{"已标记目录"}else{"误报目录"});
            ui.weak(format!("{} 个",records.len()));
            let mut all=!records.is_empty() && records.iter().all(|r|self.review_selected.contains(&r.folder.path));
            if ui.add_enabled(enabled && !records.is_empty(),egui::Checkbox::new(&mut all,"全选")).changed(){
                if all{self.review_selected.extend(records.iter().map(|r|r.folder.path.clone()));}else{self.review_selected.clear();}
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                if ui.add_enabled(enabled && !self.review_selected.is_empty(),egui::Button::new(format!("重置 ({})",self.review_selected.len()))).clicked(){self.confirm_reset=true;}
                if ui.add_enabled(enabled && !self.review_selected.is_empty(),egui::Button::new("移动到…")).clicked(){*action=Some(Action::MoveBatch);}
            });
        });
        ui.separator();
        if records.is_empty(){ui.weak(if self.busy{"正在读取记录…"}else{"暂无记录"});return;}
        let mut rows=vec![];
        for r in records{
            rows.push((r,None,None));
            if !self.review_expanded.contains(&r.folder.path){continue;}
            if r.members.is_empty(){
                for i in 0..r.folder.rows.len(){rows.push((r,Some(&r.folder),Some(i)));}
            }else{
                for m in &r.members{
                    let f=&m.folder;
                    rows.push((r,Some(f),None));
                    if self.review_expanded.contains(&f.path) || f.path==r.folder.path{
                        for i in 0..f.rows.len(){rows.push((r,Some(f),Some(i)));}
                    }
                }
            }
        }
        egui::ScrollArea::vertical().auto_shrink([false,false]).show_rows(ui,27.0,rows.len(),|ui,range|{
            for i in range {
                let (r,album,index)=rows[i];let f=album.unwrap_or(&r.folder);let p=&f.path;
                if let Some(index)=index{
                    let row=&f.rows[index];
                    ui.horizontal(|ui|{
                        ui.add_space(40.0);
                        let detail=row.inspection.as_ref().map(|v|format!("{} {}",finding(v.finding),v.detail)).unwrap_or_else(||"未检测".into());
                        let w=(ui.available_width()-225.0).max(90.0);
                        let label=ui.add_sized([w,22.0],egui::Label::new(row.path.file_name().unwrap_or_default().to_string_lossy()).truncate().sense(egui::Sense::click()));
                        if label.double_clicked(){*action=Some(Action::Spek(row.path.clone()));}
                        label.on_hover_text(friendly(&row.path));
                        ui.add_sized([135.0,22.0],egui::Label::new(&detail).truncate()).on_hover_text(detail);
                        if ui.small_button("Spek ↗").clicked(){*action=Some(Action::Spek(row.path.clone()));}
                    });
                }else if album.is_some(){
                    ui.horizontal(|ui|{
                        ui.add_space(40.0);
                        let label=f.path.strip_prefix(&r.folder.path).ok().filter(|p|!p.as_os_str().is_empty()).unwrap_or(&f.path);
                        let resp=ui.add(egui::Label::new(egui::RichText::new(format!("▸ {} · {} 首",label.to_string_lossy(),f.rows.len())).color(egui::Color32::from_rgb(230,183,106))).sense(egui::Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() && f.path!=r.folder.path{if !self.review_expanded.remove(p){self.review_expanded.insert(p.clone());}}
                        resp.context_menu(|ui|{if ui.button("打开目录").clicked(){*action=Some(Action::Open(p.clone()));ui.close_menu();}});
                    });
                }else{
                    ui.horizontal(|ui|{
                        let mut checked=self.review_selected.contains(p);
                        if ui.add_enabled(enabled,egui::Checkbox::without_text(&mut checked)).changed(){
                            if checked{self.review_selected.insert(p.clone());}else{self.review_selected.remove(p);}
                        }
                        if ui.small_button(if self.review_expanded.contains(p){"▾"}else{"▸"}).on_hover_cursor(egui::CursorIcon::PointingHand).clicked(){
                            if !self.review_expanded.remove(p){self.review_expanded.insert(p.clone());}
                        }
                        let w=(ui.available_width()-100.0).max(90.0);
                        let label=ui.add_sized([w,22.0],egui::Label::new(egui::RichText::new(friendly(p)).color(if kind==ReviewKind::Marked{egui::Color32::LIGHT_RED}else{egui::Color32::from_rgb(120,195,145)})).truncate().sense(egui::Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if label.clicked(){if !self.review_expanded.remove(p){self.review_expanded.insert(p.clone());}}
                        label.on_hover_text(friendly(p)).context_menu(|ui|{
                            if ui.button("打开目录").clicked(){*action=Some(Action::Open(p.clone()));ui.close_menu();}
                            if ui.add_enabled(enabled,egui::Button::new("重置此目录")).clicked(){*action=Some(Action::Reset(p.clone()));ui.close_menu();}
                            if ui.add_enabled(enabled,egui::Button::new("移动到…")).clicked(){*action=Some(Action::Move(p.clone()));ui.close_menu();}
                        });
                        ui.weak(if r.members.is_empty(){format!("{} 首",f.rows.len())}else{format!("{} 个专辑",r.members.len())});
                    });
                }
            }
        });
    }
    fn delete(&mut self) {
        let Some(root)=self.root.clone() else {return};
        let folders:Vec<_>=self.selected_deletable().iter().filter_map(|p|self.results.get(p).cloned()).collect();
        if folders.is_empty() {return;}
        let permanent=self.permanent;
        self.confirm=false; self.busy=true; self.deleting=true; self.status="正在删除已核对目录…".into();
        let (tx,rx)=mpsc::channel();self.rx=Some(rx);
        std::thread::spawn(move || {
            let mut removed=vec![]; let mut errors=vec![];
            for f in folders {
                match scan::delete_folder(scan::scope(&root,&f.path),&f,permanent) {
                    Ok(())=>removed.push(f.path),
                    Err(e)=>errors.push(format!("{}: {e}",friendly(&f.path))),
                }
            }
            if !removed.is_empty() {
                let cache_path=persistence::beside_exe("FLK.cache.json");
                match persistence::Cache::load(&cache_path) {
                    Ok(mut c)=>{
                        let mut changed=false;
                        for p in &removed {changed |= c.entries.remove(p).is_some();changed |= c.false_positives.remove(p).is_some();changed |= c.restored.remove(p).is_some();changed |= c.tracked.remove(p).is_some();}
                        if changed {if let Err(e)=c.save(&cache_path){errors.push(format!("更新验证缓存失败: {e}"));}}
                    }
                    Err(e)=>errors.push(format!("读取验证缓存失败: {e}")),
                }
            }
            let _=tx.send(Event::Deleted {removed,errors});
        });
    }
    fn choose_spek(&mut self) {
        if let Some(path)=rfd::FileDialog::new().add_filter("Spek", &["exe"]).pick_file() {
            self.cfg.spek=friendly(&path);
        }
    }
    fn launch(&mut self,path:&Path) {
        if self.cfg.spek.trim().is_empty() {self.choose_spek();}
        if self.cfg.spek.trim().is_empty() {return;}
        if let Err(e)=Command::new(&self.cfg.spek).arg(friendly(path)).spawn() {
            self.status=format!("Spek 启动失败: {e}");
        }
    }
}
impl Drop for App {
    fn drop(&mut self) {
        self.cancel.store(true,Ordering::Relaxed);
        if let Ok(data)=serde_json::to_vec_pretty(&self.cfg) { let _=fs::write(config_path(),data); }
    }
}
enum Action { Full(PathBuf), Open(PathBuf), Spek(PathBuf), Delete(PathBuf), Mark(PathBuf), FalsePositive(PathBuf), Reset(PathBuf), Move(PathBuf), MoveBatch, Parent(PathBuf,ReviewKind), ParentBatch(ReviewKind) }

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.collect();
        if self.busy {ctx.request_repaint_after(Duration::from_millis(80));}
        let rect=ctx.input(|i|i.screen_rect());
        self.cfg.width=rect.width().max(760.0); self.cfg.height=rect.height().max(500.0);
        egui::TopBottomPanel::top("setup").show(ctx,|ui|{
            ui.add_space(5.0);
            ui.horizontal(|ui|{
                let active=!self.confirm_reset && self.parent_plan.is_none() && self.pending_move.is_none() && !self.busy && !self.confirm && !self.confirm_mark && !self.confirm_false && !self.confirm_clear && self.pending_list_delete.is_none() && self.history_edit.is_none();
                if ui.add_enabled(active,egui::SelectableLabel::new(self.page==Page::Current,"当前分析结果")).clicked(){self.page=Page::Current;}
                if ui.add_enabled(active,egui::SelectableLabel::new(self.page==Page::History,"历史分析列表")).clicked() && self.page!=Page::History {
                    self.page=Page::History;self.refresh_history();
                }
                for (page,label) in [(Page::Marked,"已标记目录"),(Page::FalsePositive,"误报目录")]{
                    if ui.add_enabled(active,egui::SelectableLabel::new(self.page==page,label)).clicked() && self.page!=page{
                        self.page=page;self.review_selected.clear();self.review_expanded.clear();self.refresh_reviews();
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                    if ui.button("Spek 设置").clicked(){self.choose_spek();}
                    ui.weak(if self.cfg.spek.is_empty() {"未指定 Spek"} else {"Spek 已配置"});
                });
            });
            ui.separator();
            if self.page!=Page::Current {
                ui.horizontal(|ui|{
                    ui.label(&self.status);
                    let errors=if self.page==Page::History{&self.history_errors}else{&self.errors};
                    if !errors.is_empty() && ui.button(format!("错误 ({})",errors.len())).clicked(){self.show_errors=true;}
                });
                return;
            }
            ui.add_enabled_ui(!self.busy && self.parent_plan.is_none() && self.pending_move.is_none() && !self.confirm && !self.confirm_mark && !self.confirm_false && !self.confirm_clear && self.pending_list_delete.is_none(),|ui| {
                ui.horizontal(|ui|{
                    ui.label("工作目录");
                    let width=(ui.available_width()-80.0).max(100.0);
                    ui.add(egui::TextEdit::singleline(&mut self.cfg.root).desired_width(width));
                    if ui.button("浏览…").clicked(){
                        if let Some(p)=rfd::FileDialog::new().pick_folder(){self.cfg.root=friendly(&p);}
                    }
                });
                ui.horizontal_wrapped(|ui|{
                    ui.radio_value(&mut self.cfg.quick,true,"快速分析");
                    ui.add_enabled(self.cfg.quick,egui::DragValue::new(&mut self.cfg.samples).range(1..=1000).prefix("采样 ").suffix(" 首"));
                    ui.separator();
                    ui.radio_value(&mut self.cfg.quick,false,"完整分析");
                    ui.add_enabled(!self.cfg.quick,egui::DragValue::new(&mut self.cfg.threshold).range(1..=100).prefix("阈值 ").suffix("%"));
                    ui.separator();
                    ui.checkbox(&mut self.cfg.narrowed,"计入高频收窄");
                    ui.checkbox(&mut self.cfg.upsampled,"计入疑似升频");
                });
                ui.horizontal(|ui|{
                    ui.checkbox(&mut self.cfg.auto,"自动线程");
                    ui.add_enabled(!self.cfg.auto,egui::DragValue::new(&mut self.cfg.jobs).range(1..=32).suffix(" 线程"));
                    ui.weak(&self.disk);
                    ui.separator();
                    ui.checkbox(&mut self.cfg.bypass_cache,"跳过验证缓存");
                });
            });
            ui.horizontal(|ui|{
                if ui.add_enabled(!self.busy && self.parent_plan.is_none() && self.pending_move.is_none() && !self.confirm && !self.confirm_mark && !self.confirm_false && !self.confirm_clear && self.pending_list_delete.is_none() && !self.cfg.root.trim().is_empty(),egui::Button::new("开始分析").fill(egui::Color32::from_rgb(27,100,70))).clicked(){self.start(None);}
                if ui.add_enabled(self.scanning && !self.cancel.load(Ordering::Relaxed),egui::Button::new("停止")).clicked(){
                    self.cancel.store(true,Ordering::Relaxed);self.status="正在停止，等待当前文件完成…".into();
                }
                ui.label(&self.status);
                if !self.errors.is_empty() && ui.button(format!("错误 ({})",self.errors.len())).clicked(){self.show_errors=true;}
            });
            let ratio=if self.total==0{if self.cached>0 {1.0}else{0.0}}else{self.done as f32/self.total as f32};
            ui.add(egui::ProgressBar::new(ratio.clamp(0.0,1.0)).text(format!("{} / {} 文件 · {} 个待分析目录 · 缓存跳过 {} · 新增标记 {}",self.done,self.total,self.dirs,self.cached,self.marked)));
            ui.add_space(4.0);
        });
        if self.busy && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.scanning {
                self.cancel.store(true,Ordering::Relaxed);
                self.status="正在停止并保存已完成目录缓存，请稍后关闭…".into();
            } else { self.status="后台任务未完成，请稍后关闭…".into(); }
        }
        if self.page==Page::Current {egui::TopBottomPanel::bottom("summary").show(ctx,|ui|{
            let count:usize=self.results.values().map(|f|f.rows.len()).sum();
            let bytes:u64=self.results.values().map(|f|f.bytes()).sum();
            ui.label(format!("可疑目录 {} · 涉及音频 {} · {}",self.results.len(),count,size(bytes)));
            if !self.missing_cached.is_empty() {
                ui.colored_label(egui::Color32::from_rgb(230,183,106),format!("{} 个缓存可疑目录未载入对应结果；请载入历史列表或跳过缓存重扫。",self.missing_cached.len()));
            }
            ui.weak("Fake 为启发式可疑结果，不代表音源真实性已证实。请用 Spek 人工复核。");
        });}
        let mut action=None;
        egui::CentralPanel::default().show(ctx,|ui|{
            if self.page==Page::History {self.history_ui(ui);return;}
            if self.page!=Page::Current {self.reviews_ui(ui,&mut action);return;}
            ui.horizontal(|ui|{
                ui.heading("Fake 目录");
                let all:Vec<_>=self.results.keys().cloned().collect();
                let mut checked=!all.is_empty() && all.iter().all(|p|self.selected.contains(p));
                if ui.add_enabled(!self.busy && self.parent_plan.is_none() && self.pending_move.is_none() && !self.confirm && !self.confirm_mark && !self.confirm_false && !self.confirm_clear && self.pending_list_delete.is_none() && !all.is_empty(),egui::Checkbox::new(&mut checked,"全选")).changed(){
                    if checked{self.selected.extend(all);}else{self.selected.clear();}
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                    let enabled=!self.busy && self.parent_plan.is_none() && self.pending_move.is_none() && !self.confirm && !self.confirm_mark && !self.confirm_false && !self.confirm_clear && self.pending_list_delete.is_none();
                    let count=self.selected_deletable().len();
                    if ui.add_enabled(enabled && count>0,egui::Button::new(format!("删除 ({count})")).fill(egui::Color32::from_rgb(120,40,42))).clicked(){
                        self.confirm=true;self.permanent=false;self.typed.clear();
                    }
                    if ui.add_enabled(enabled && self.selected.iter().any(|p|self.results.get(p).is_some_and(|f|self.root.as_ref().is_some_and(|r|scan::markable(scan::scope(r,&f.path),f)))),egui::Button::new(format!("标记 ({})",self.selected.len()))).clicked(){
                        self.confirm_mark=true;
                    }
                    if ui.add_enabled(enabled && !self.selected.is_empty(),egui::Button::new(format!("误报 ({})",self.selected.len()))).clicked(){self.confirm_false=true;}
                });
            });
            ui.add_enabled_ui(!self.busy && self.parent_plan.is_none() && self.pending_move.is_none() && !self.confirm && !self.confirm_mark && !self.confirm_false && !self.confirm_clear && self.pending_list_delete.is_none(),|ui| {
                ui.horizontal_wrapped(|ui|{
                    if ui.add_enabled(self.root.is_some(),egui::Button::new("保存分析结果列表")).clicked(){self.save_list();}
                    if ui.add_enabled(!self.results.is_empty(),egui::Button::new("清空列表")).clicked(){self.confirm_clear=true;}
                    let can_parent=self.root.as_ref().is_some_and(|r|!review::parent_targets(r,self.selected.iter().cloned()).is_empty());
                    if ui.add_enabled(can_parent,egui::Button::new("标记（父目录）")).clicked(){action=Some(Action::ParentBatch(ReviewKind::Marked));}
                    if ui.add_enabled(can_parent,egui::Button::new("误报（父目录）")).clicked(){action=Some(Action::ParentBatch(ReviewKind::FalsePositive));}
                    if ui.add_enabled(!self.selected.is_empty(),egui::Button::new("移动到…")).clicked(){action=Some(Action::MoveBatch);}
                });
            });
            ui.separator();
            if self.results.is_empty() {ui.weak(if self.busy {"等待可疑目录…"} else {"暂无可疑目录"});}
            let rows:Vec<_>=self.results.iter().flat_map(|(p,f)| {
                std::iter::once((p,None)).chain((0..if self.expanded.contains(p){f.rows.len()}else{0}).map(move|i|(p,Some(i))))
            }).collect();
            egui::ScrollArea::vertical().auto_shrink([false,false]).show_rows(ui,27.0,rows.len(),|ui,range|{
                for i in range {
                    let (p,index)=rows[i];
                    let f=&self.results[p];
                    if let Some(index)=index {
                        let r=&f.rows[index];
                        ui.horizontal(|ui|{
                            ui.add_space(40.0);
                            let detail=r.inspection.as_ref().map(|v| {
                                let hz=v.cutoff_hz.map(|hz|format!(" · {:.1} kHz",hz/1000.0)).unwrap_or_default();
                                format!("{}{} {}",finding(v.finding),hz,v.detail)
                            }).unwrap_or_else(||"未检测".into());
                            let color=if r.inspection.as_ref().is_some_and(|v|f.options.fake(v.finding)){egui::Color32::LIGHT_RED}else{egui::Color32::GRAY};
                            let w=(ui.available_width()-245.0).max(100.0);
                            let label=ui.add_sized([w,22.0],egui::Label::new(egui::RichText::new(r.path.file_name().unwrap_or_default().to_string_lossy()).color(egui::Color32::from_rgb(190,190,194))).truncate().sense(egui::Sense::click()));
                            if label.double_clicked(){action=Some(Action::Spek(r.path.clone()));}
                            label.on_hover_text(friendly(&r.path));
                            ui.add_sized([145.0,22.0],egui::Label::new(egui::RichText::new(&detail).color(color)).truncate()).on_hover_text(detail);
                            if ui.small_button("Spek ↗").clicked(){action=Some(Action::Spek(r.path.clone()));}
                        });
                    }else{
                        ui.horizontal(|ui|{
                            let can=self.root.as_ref().is_some_and(|r|scan::deletable(scan::scope(r,&f.path),f));
                            let mut checked=self.selected.contains(p);
                            if ui.add_enabled(!self.busy && self.parent_plan.is_none() && self.pending_move.is_none() && !self.confirm && !self.confirm_mark && !self.confirm_false && !self.confirm_clear && self.pending_list_delete.is_none(),egui::Checkbox::without_text(&mut checked)).changed(){
                                if checked{self.selected.insert(p.clone());}else{self.selected.remove(p);}
                            }
                            if ui.small_button(if self.expanded.contains(p){"▾"}else{"▸"}).on_hover_cursor(egui::CursorIcon::PointingHand).clicked(){
                                if !self.expanded.remove(p){self.expanded.insert(p.clone());}
                            }
                            let rel=self.root.as_ref().and_then(|r|p.strip_prefix(r).ok()).filter(|v|!v.as_os_str().is_empty()).unwrap_or(p);
                            let w=(ui.available_width()-260.0).max(90.0);
                            let label=rel.to_string_lossy();
                            let mut job=egui::text::LayoutJob::default();
                            let font=egui::TextStyle::Body.resolve(ui.style());
                            for (i,part) in label.split('☠').enumerate(){
                                if i>0{job.append("☠",0.0,egui::TextFormat{font_id:font.clone(),color:egui::Color32::from_rgb(255,60,60),..Default::default()});}
                                job.append(part,0.0,egui::TextFormat{font_id:font.clone(),color:egui::Color32::from_rgb(230,183,106),..Default::default()});
                            }
                            let resp=ui.add_sized([w,22.0],egui::Label::new(job).truncate().sense(egui::Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
                            if resp.clicked(){if !self.expanded.remove(p){self.expanded.insert(p.clone());}}
                            resp.on_hover_text(friendly(p)).context_menu(|ui|{
                                if ui.button("打开目录").clicked(){action=Some(Action::Open(p.clone()));ui.close_menu();}
                                if ui.add_enabled(!self.busy && self.parent_plan.is_none() && self.pending_move.is_none() && !self.confirm && !self.confirm_mark && !self.confirm_false && !self.confirm_clear && self.pending_list_delete.is_none(),egui::Button::new(if f.quick{"补做完整分析"}else{"重新完整分析"})).clicked(){action=Some(Action::Full(p.clone()));ui.close_menu();}
                                let enabled=!self.busy && self.parent_plan.is_none() && self.pending_move.is_none() && !self.confirm && !self.confirm_mark && !self.confirm_false && !self.confirm_clear && self.pending_list_delete.is_none();
                                let markable=self.root.as_ref().is_some_and(|r|scan::markable(scan::scope(r,&f.path),f));
                                if ui.add_enabled(enabled && markable,egui::Button::new("标记此目录")).clicked(){action=Some(Action::Mark(p.clone()));ui.close_menu();}
                                if ui.add_enabled(enabled,egui::Button::new("误报此目录")).clicked(){action=Some(Action::FalsePositive(p.clone()));ui.close_menu();}
                                let parent_ok=self.root.as_ref().is_some_and(|r|p.parent().is_some_and(|x|x!=r && x.starts_with(r)));
                                if ui.add_enabled(enabled && parent_ok,egui::Button::new("标记（父目录）")).clicked(){action=Some(Action::Parent(p.clone(),ReviewKind::Marked));ui.close_menu();}
                                if ui.add_enabled(enabled && parent_ok,egui::Button::new("误报（父目录）")).clicked(){action=Some(Action::Parent(p.clone(),ReviewKind::FalsePositive));ui.close_menu();}
                                if ui.add_enabled(enabled && self.root.as_ref().is_some_and(|r|p!=r),egui::Button::new("移动到…")).clicked(){action=Some(Action::Move(p.clone()));ui.close_menu();}
                                if ui.add_enabled(enabled && can,egui::Button::new("删除此目录")).clicked(){action=Some(Action::Delete(p.clone()));ui.close_menu();}
                                if !can {ui.weak("根目录、含子目录或链接目录、未核对的历史结果不可删除");}
                            });
                            ui.add_sized([155.0,22.0],egui::Label::new(egui::RichText::new(format!("{} {}/{} · {:.0}%",if f.quick{"采样"}else{"完整"},f.fake,f.denominator(),f.ratio())).color(egui::Color32::LIGHT_RED)));
                            ui.weak(format!("{} 首",f.rows.len()));
                        });
                    }
                }
            });

        });
        match action {
            Some(Action::Full(p))=>self.start(Some(p)),
            Some(Action::Open(p))=>{if let Err(e)=Command::new("explorer.exe").arg(friendly(&p)).spawn(){self.status=e.to_string();}},
            Some(Action::Spek(p))=>self.launch(&p),
            Some(Action::Delete(p))=>{self.selected.clear();self.selected.insert(p);self.confirm=true;self.permanent=false;self.typed.clear();},
            Some(Action::Mark(p))=>{self.selected.clear();self.selected.insert(p);self.confirm_mark=true;},
            Some(Action::FalsePositive(p))=>{self.selected.clear();self.selected.insert(p);self.confirm_false=true;},
            Some(Action::Reset(p))=>{self.review_selected.clear();self.review_selected.insert(p);self.confirm_reset=true;},
            Some(Action::Move(p))=>{if self.page==Page::Current{self.selected.clear();self.selected.insert(p);}else{self.review_selected.clear();self.review_selected.insert(p);}self.choose_move();},
            Some(Action::MoveBatch)=>self.choose_move(),
            Some(Action::Parent(p,kind))=>{self.selected.clear();self.selected.insert(p);self.plan_parent(kind);},
            Some(Action::ParentBatch(kind))=>self.plan_parent(kind),
            None=>{}
        };
        if let Some(plan)=self.parent_plan.as_ref(){
            let mut decision=None;
            egui::Window::new("确认父目录操作").collapsible(false).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0]).show(ctx,|ui|{
                ui.label(format!("{} {} 个父目录，涵盖 {} 个音频目录。",if plan.kind==ReviewKind::Marked{"标记"}else{"确认误报"},plan.groups.len(),plan.groups.iter().map(|r|r.members.len()).sum::<usize>()));
                if plan.other>0{ui.colored_label(egui::Color32::LIGHT_RED,format!("其中 {} 个目录没有当前有效的可疑检测证据，包括未扫描或未命中的目录。",plan.other));}
                egui::ScrollArea::vertical().max_height(180.0).show(ui,|ui|{for r in &plan.groups{ui.label(friendly(&r.folder.path));}});
                ui.weak("本操作覆盖整个父目录；标记只修改父目录名称。");
                ui.horizontal(|ui|{if ui.button("取消").clicked(){decision=Some(false);}if ui.button("确认").clicked(){decision=Some(true);}});
            });
            if let Some(yes)=decision{if let Some(plan)=self.parent_plan.take(){if yes{self.list_job(move||review::apply_parent(&persistence::beside_exe("FLK.cache.json"),&persistence::history_dir(),plan));}}}
        }
        if let Some((paths,dest))=self.pending_move.as_ref(){
            let mut decision=None;
            egui::Window::new("确认移动目录").collapsible(false).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0]).show(ctx,|ui|{
                ui.label(format!("移动 {} 个目录到 {}",paths.len(),friendly(dest)));
                egui::ScrollArea::vertical().max_height(180.0).show(ui,|ui|{for p in paths{ui.label(friendly(p));}});
                ui.weak("保留原状态；同名目录不覆盖，跨盘移动先校验再清理源文件。");
                ui.horizontal(|ui|{if ui.button("取消").clicked(){decision=Some(false);}if ui.button("移动").clicked(){decision=Some(true);}});
            });
            if let Some(yes)=decision{if yes{self.execute_move();}else{self.pending_move=None;}}
        }
        if self.confirm {
            egui::Window::new("确认删除目录").collapsible(false).resizable(true).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0]).show(ctx,|ui|{
                let eligible=self.selected_deletable();
                ui.label(format!("即将删除 {} 个目录（包含其中所有文件）：",eligible.len()));
                if eligible.len()!=self.selected.len(){ui.weak(format!("{} 个受保护目录将跳过，不会删除。",self.selected.len()-eligible.len()));}
                egui::ScrollArea::vertical().max_height(180.0).show(ui,|ui|{
                    for p in &eligible {ui.label(friendly(p));}
                });
                ui.label(egui::RichText::new("检测可能误报，回收站不可用时不会自动永久删除。").color(egui::Color32::LIGHT_RED));
                ui.checkbox(&mut self.permanent,"永久删除（不可恢复）");
                if self.permanent {ui.label("输入 DELETE 确认永久删除");ui.text_edit_singleline(&mut self.typed);}
                ui.horizontal(|ui|{
                    if ui.button("取消").clicked(){self.confirm=false;}
                    if ui.add_enabled(!self.busy && (!self.permanent || self.typed=="DELETE"),egui::Button::new(if self.permanent{"永久删除"}else{"移入回收站"})).clicked(){self.delete();}
                });
            });
        }
        if self.confirm_mark {
            egui::Window::new("确认标记目录").collapsible(false).resizable(true).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0]).show(ctx,|ui|{
                ui.label(format!("为选中的 {} 个目录名称添加前缀「☠ 」",self.selected.len()));
                ui.weak("只重命名目录，不修改音频；成功后移入已标记目录页。");
                ui.horizontal(|ui|{
                    if ui.button("取消").clicked(){self.confirm_mark=false;}
                    if ui.button("标记").clicked(){self.review_selected(ReviewKind::Marked);}
                });
            });
        }
        if self.confirm_false {
            egui::Window::new("确认误报").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0]).show(ctx,|ui|{
                ui.label(format!("将 {} 个选中目录标记为人工确认的误报？",self.selected.len()));
                ui.weak("不改名、不删文件；移入误报目录页。音频变化或跳过缓存重扫后重新判定。");
                ui.horizontal(|ui|{
                    if ui.button("取消").clicked(){self.confirm_false=false;}
                    if ui.button("确认误报").clicked(){self.review_selected(ReviewKind::FalsePositive);}
                });
            });
        }
        if self.confirm_reset {
            egui::Window::new("重置人工标记").collapsible(false).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0]).show(ctx,|ui|{
                ui.label(format!("重置 {} 个目录？",self.review_selected.len()));
                ui.weak("已标记目录会移除骷髅前缀；未变化的原始结果恢复待处理，其他需重新扫描。");
                ui.horizontal(|ui|{
                    if ui.button("取消").clicked(){self.confirm_reset=false;}
                    if ui.button("重置").clicked(){self.reset_selected();}
                });
            });
        }
        if self.confirm_clear {
            egui::Window::new("清空结果列表").collapsible(false).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0]).show(ctx,|ui|{
                ui.label("仅清空当前列表，不删除音乐、已保存列表或验证缓存。");
                ui.horizontal(|ui|{
                    if ui.button("取消").clicked(){self.confirm_clear=false;}
                    if ui.button("清空").clicked(){
                        self.results.clear();self.selected.clear();self.expanded.clear();self.confirm_clear=false;
                    }
                });
            });
        }
        if let Some(mut row)=self.history_edit.clone() {
            let mut close=false;
            let mut save=false;
            egui::Window::new("改名 / 注释").collapsible(false).resizable(true).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0]).show(ctx,|ui|{
                ui.label("列表名称");
                ui.add(egui::TextEdit::singleline(&mut row.name).desired_width(340.0));
                ui.label("注释");
                ui.add(egui::TextEdit::multiline(&mut row.note).desired_width(340.0).desired_rows(3));
                ui.horizontal(|ui|{
                    if ui.button("取消").clicked(){close=true;}
                    if ui.add_enabled(!row.name.trim().is_empty(),egui::Button::new("保存")).clicked(){save=true;close=true;}
                });
            });
            if save {
                self.history_job(move|dir|persistence::edit_history(dir,&row.path,&row.name,&row.note).map(|_|"历史记录已更新".into()));
                self.history_edit=None;
            } else if close {self.history_edit=None;} else {self.history_edit=Some(row);}
        }
        if let Some(row)=self.pending_list_delete.clone() {
            egui::Window::new("删除历史分析列表").collapsible(false).anchor(egui::Align2::CENTER_CENTER,[0.0,0.0]).show(ctx,|ui|{
                ui.label(&row.name);
                ui.label("只将历史列表移入回收站，不删除音乐或验证缓存。");
                ui.horizontal(|ui|{
                    if ui.button("取消").clicked(){self.pending_list_delete=None;}
                    if ui.button("删除").clicked(){
                        self.pending_list_delete=None;
                        self.history_job(move|dir|persistence::delete_history(dir,&row.path).map(|_|"已将历史列表移入回收站".into()));
                    }
                });
            });
        }
        if self.show_errors {
            egui::Window::new("处理错误").open(&mut self.show_errors).resizable(true).show(ctx,|ui|{
                egui::ScrollArea::vertical().max_height(320.0).show(ui,|ui|{for error in if self.page==Page::History{&self.history_errors}else{&self.errors}{ui.label(error);}});
            });
        }
    }
}

fn main() -> eframe::Result {
    let cfg=load();
    let options=eframe::NativeOptions {
        viewport:egui::ViewportBuilder::default().with_inner_size([cfg.width.clamp(760.0,3000.0),cfg.height.clamp(500.0,2000.0)]).with_min_inner_size([760.0,500.0])
            .with_icon(egui::IconData { rgba: include_bytes!("../assets/flk.rgba").to_vec(), width:64, height:64 }),
        ..Default::default()
    };
    eframe::run_native("Fake Lossless Killer",options,Box::new(move|cc|Ok(Box::new(App::new(cc,cfg)))))
}
