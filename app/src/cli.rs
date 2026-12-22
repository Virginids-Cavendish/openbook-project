//! Native import preview/apply commands. Never contacts GitHub or an AI provider.
use clap::Args;
use openbook_server::chapter::validate_chapter;
use openbook_server::store::{
    import_site_book, load_json, project_info, re_chapter_id, re_site_key, RESERVED_DATA_DIRS,
};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, fs, io::{self, Read, Write}, path::{Path, PathBuf}};

#[derive(Args, Debug)]
pub struct ImportArgs {
    /// Existing source book folder.
    #[arg(long)]
    pub path: PathBuf,
    #[arg(long)]
    pub edition: String,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub author: Option<String>,
    #[arg(long)]
    pub start: Option<String>,
    /// Optional stable book identifier; without it import creates a fresh book.
    #[arg(long)]
    pub book_id: Option<String>,
    /// Write an unpublished copy. Without this flag, preview only.
    #[arg(long)]
    pub apply: bool,
}

#[derive(Args, Debug)]
pub struct BatchArgs {
    /// JSON array of book_id/path/edition entries, relative paths beside the manifest.
    #[arg(long)]
    pub manifest: PathBuf,
    /// Write unpublished copies; default only validates.
    #[arg(long)]
    pub apply: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    book_id: String,
    path: String,
    edition: String,
    title: Option<String>,
    author: Option<String>,
    start: Option<String>,
    #[serde(default)]
    chapters: Vec<String>,
}

struct Job {
    key: String,
    work_id: Option<String>,
    source: PathBuf,
    edition: String,
    title: String,
    author: String,
    start: String,
    expected: Vec<String>,
    color: u8,
}

type Result<T> = std::result::Result<T, String>;

fn expand(path: &Path) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return PathBuf::from(home).join(rest);
        }
    }
    path.to_path_buf()
}

fn path_error(error: impl std::fmt::Display) -> String { error.to_string() }

fn read_value(path: &Path) -> Result<Value> {
    load_json(path).map_err(path_error)
}

fn stable_key(work_id: &str, edition: &str) -> Result<String> {
    if work_id.is_empty() || work_id.len() > 40 ||
        !work_id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err("book_id 应为 1–40 位小写字母、数字或短横线".into());
    }
    let suffix = hex::encode(Sha256::digest(edition.as_bytes()));
    Ok(format!("{}-{}", work_id, &suffix[..20]))
}

fn make_job(entry: Entry, base: &Path, color: u8) -> Result<Job> {
    if entry.path.trim().is_empty() || entry.edition.is_empty() {
        return Err("请填写 path 和 edition".into());
    }
    if entry.chapters.iter().any(|c| !re_chapter_id().is_match(c)) {
        return Err("chapters 应为章节编号数组".into());
    }
    let key = stable_key(&entry.book_id, &entry.edition)?;
    let source = base.join(expand(Path::new(&entry.path))).canonicalize().map_err(path_error)?;
    let info = project_info(&source);
    let field = |k: &str| info.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let default_title = field("title");
    let title = entry.title.filter(|v| !v.is_empty()).unwrap_or_else(|| {
        if !default_title.is_empty() { default_title } else { source.file_name().unwrap_or_default().to_string_lossy().into_owned() }
    });
    Ok(Job { key, work_id:Some(entry.book_id), source, edition:entry.edition,
        title, author:entry.author.unwrap_or_else(||field("author")),
        start:entry.start.filter(|v|!v.is_empty()).unwrap_or_else(||field("start")),
        expected:entry.chapters, color })
}

fn chapter_names(dir: &Path) -> Result<BTreeSet<String>> {
    if !dir.is_dir() || dir.canonicalize().map_err(path_error)? != dir {
        return Err("章节目录不存在或包含链接".into());
    }
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(dir).map_err(path_error)? {
        let entry = entry.map_err(path_error)?;
        let p = entry.path();
        if p.extension().and_then(|s|s.to_str()) != Some("json") { continue; }
        let stem = p.file_stem().and_then(|s|s.to_str()).ok_or("无效章节文件名")?;
        if !re_chapter_id().is_match(stem) || !entry.file_type().map_err(path_error)?.is_file()
            || p.canonicalize().map_err(path_error)? != p {
            return Err(format!("无效章节文件或链接：{}", p.display()));
        }
        names.insert(stem.to_owned());
    }
    Ok(names)
}

fn prevalidate(job: &Job) -> Result<()> {
    if !re_site_key().is_match(&job.key) || !re_chapter_id().is_match(&job.edition)
        || RESERVED_DATA_DIRS.contains(&job.edition.as_str()) {
        return Err("无效书号或译本名".into());
    }
    let data=job.source.join("数据");
    let original=chapter_names(&data.join("原文"))?;
    let translated=chapter_names(&data.join(&job.edition))?;
    if original.is_empty() {return Err("没有原文章节".into());}
    if translated.is_empty() {return Err("找不到指定译本".into());}
    let mut wanted = translated;
    wanted.extend(job.expected.iter().cloned());
    let missing:Vec<_>=wanted.difference(&original).cloned().collect();
    if !missing.is_empty(){return Err(format!("缺少原文章节：{}", missing.join("、")));}
    if !job.start.is_empty() && !original.contains(&job.start){return Err("起始章不存在".into());}
    Ok(())
}

fn hash_file(path: &Path) -> Result<String> {
    let mut file=fs::File::open(path).map_err(path_error)?;
    let mut hash=Sha256::new();
    let mut buf=[0u8;65536];
    loop {
        let n=file.read(&mut buf).map_err(path_error)?;
        if n==0 {break;}
        hash.update(&buf[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

fn collect_hashes(root: &Path, dir: &Path, hashes: &mut BTreeMap<String,String>) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(path_error)? {
        let entry=entry.map_err(path_error)?;
        let path=entry.path();
        let file_type=entry.file_type().map_err(path_error)?;
        if file_type.is_dir() { collect_hashes(root,&path,hashes)?; }
        else if file_type.is_file() && path != root.join("book.json") {
            let key=path.strip_prefix(root).map_err(path_error)?.to_string_lossy().replace('\\',"/");
            // Canonical imported JSON omits the final newline.
            // Normalize only generated chapter JSON, never caller source files or images.
            if key.starts_with("数据/原文/") || (key.starts_with("数据/") && !key.starts_with("数据/资源/")) {
                if path.extension().and_then(|s|s.to_str())==Some("json") {
                    let mut body=fs::read(&path).map_err(path_error)?;
                    if body.ends_with(b"\n"){body.pop();fs::write(&path,&body).map_err(path_error)?;}
                }
            }
            hashes.insert(key,hash_file(&path)?);
        } else if !file_type.is_file() {
            return Err("暂存导入中发现非普通文件".into());
        }
    }
    Ok(())
}

// Canonical import fingerprint JSON: UTF-8, sorted keys, fixed separators.
fn canonical_import_json(value: &Value) -> String {
    match value {
        Value::Array(items) => format!("[{}]",items.iter().map(canonical_import_json).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => {
            let mut keys=map.keys().collect::<Vec<_>>(); keys.sort();
            format!("{{{}}}",keys.into_iter().map(|k|format!("{}: {}",json!(k),canonical_import_json(&map[k]))).collect::<Vec<_>>().join(", "))
        }
        _=>value.to_string(),
    }
}

fn prepare_report(folder:&Path, job:&Job, meta:&Map<String,Value>, cover:Value)->Result<Value>{
    let toc=meta.get("toc").and_then(Value::as_array).ok_or("缺少目录")?;
    let start=meta.get("start").and_then(Value::as_str).ok_or("缺少起始章")?;
    let mut warnings=Vec::<String>::new();
    let mut excerpt=Vec::new();
    for chapter in toc {
        let cid=chapter["id"].as_str().ok_or("无效章号")?;
        let rows=read_value(&folder.join("数据/原文").join(format!("{}.json",cid)))?;
        let tr=read_value(&folder.join("数据").join(&job.edition).join(format!("{}.json",cid)))?;
        let (_,notes)=validate_chapter(&rows,&tr,true);
        warnings.extend(notes.into_iter().map(|n|format!("{}：{}",cid,n)));
        let mut missing=0;
        for row in rows.as_array().ok_or("原文章节格式无效")? {
            let id=row["id"].as_str().ok_or("无效段号")?;
            let kind=row["kind"].as_str().unwrap_or("");
            let translation=tr[id].as_str().unwrap_or("");
            if kind=="figure" && row.get("image").is_none(){warnings.push(format!("{} · {}：缺失或不支持的插图",cid,id));}
            else if kind!="figure" && kind!="gap" && translation.trim().is_empty(){missing+=1;}
            if cid==start && excerpt.len()<3 {
                if let Some(text)=row["text"].as_str().filter(|v|!v.is_empty()){
                    excerpt.push(json!({"id":id,"original":text.chars().take(150).collect::<String>(),"translation":translation.chars().take(150).collect::<String>()}));
                }
            }
        }
        if missing>0{warnings.push(format!("{}：{} 段缺译，阅读时显示原文",cid,missing));}
    }
    let first=toc.iter().find(|c|c["id"].as_str()==Some(start)).ok_or("起始章不存在")?;
    let mut report=json!({"id":job.key,"title":job.title,"author":job.author,"edition":job.edition,
        "count":toc.len(),"cover":cover,"first_chapter":{"id":start,"title":first["title"],"excerpt":excerpt},
        "warnings":warnings,"status":"validated"});
    for field in ["public_tags","public_source"]{ if let Some(v)=meta.get(field){report[field]=v.clone();} }
    Ok(report)
}

fn run_job(data:&Path, job:&Job, apply:bool)->Result<Value>{
    prevalidate(job)?;
    let books=data.join("books");
    let final_dir=books.join(&job.key);
    if apply {fs::create_dir_all(data).map_err(path_error)?;}
    let temp=if apply{tempfile::tempdir_in(data).map_err(path_error)?}
        else{tempfile::tempdir().map_err(path_error)?};
    let stage_books=temp.path().join("ready");
    // Contributed importer only writes inside this disposable isolated stage.
    import_site_book(&job.source,&stage_books,temp.path(),&job.key,&job.title,&job.author,
        &job.edition,&job.start,job.color,false)?;
    let staged=stage_books.join(&job.key);
    let mut meta=read_value(&staged.join("book.json"))?.as_object().ok_or("站内书目格式有误")?.clone();
    // Use the public metadata allowlist; never expose private fields.
    meta.retain(|key,_| matches!(key.as_str(),"id"|"title"|"author"|"edition"|"public"|"start"|"color"|"count"|"toc"|"public_tags"|"public_source"));
    let cover=openbook_server::store::cover_file(&job.source).and_then(|p|p.strip_prefix(&job.source).ok().map(|r|r.to_string_lossy().replace('\\',"/"))).map(Value::String).unwrap_or(Value::Null);
    let mut report=prepare_report(&staged,job,&meta,cover)?;
    if let Some(work_id)=&job.work_id {
        let mut hashes=BTreeMap::new();
        collect_hashes(&staged,&staged,&mut hashes)?;
        let mut discovery=Map::new();
        for field in ["public_tags","public_source"]{if let Some(v)=meta.get(field){discovery.insert(field.to_owned(),v.clone());}}
        let mut fingerprint=vec![json!(job.title),json!(job.author),json!(job.edition),meta["start"].clone(),meta["toc"].clone(),json!(hashes)];
        if !discovery.is_empty(){fingerprint.push(Value::Object(discovery));}
        let digest=hex::encode(Sha256::digest(canonical_import_json(&Value::Array(fingerprint)).as_bytes()));
        meta.insert("work_id".into(),json!(work_id));
        meta.insert("import_digest".into(),json!(digest));
        if fs::symlink_metadata(&final_dir).is_ok(){
            let existing_path=final_dir.join("book.json");
            if fs::symlink_metadata(&final_dir).map_err(path_error)?.file_type().is_symlink()
                || !existing_path.is_file() || fs::symlink_metadata(&existing_path).map_err(path_error)?.file_type().is_symlink(){
                return Err("目标书号已存在，但不是可识别的站内版本".into());
            }
            let previous=read_value(&existing_path)?;
            if previous["work_id"]==json!(work_id) && previous["edition"]==json!(job.edition) && previous["import_digest"]==json!(digest){
                report["status"]=json!("existing");
                return Ok(report);
            }
            return Err("该书目和版次已存在，来源内容不同或无法确认原导入摘要；保留现有版本，请另建版次".into());
        }
    } else if fs::symlink_metadata(&final_dir).is_ok() {return Err("书号已存在，请换用新的书号".into());}
    if apply {
        fs::create_dir_all(&books).map_err(path_error)?;
        if fs::symlink_metadata(&final_dir).is_ok(){return Err("书号已存在；请重试核对".into());}
        openbook_server::store::atomic_write_json(&staged.join("book.json"),&meta).map_err(path_error)?;
        fs::rename(&staged,&final_dir).map_err(path_error)?;
        report["status"]=json!("imported");
    }
    Ok(report)
}

fn ensure_site_mode()->Result<()>{
    if std::env::var_os("OBL_BOOKS_DIR").is_some_and(|s|!s.is_empty()){
        return Err("直读模式只读，不能导入站内副本".into());
    }
    Ok(())
}
pub fn import(data:&Path,args:ImportArgs)->Result<bool>{
    ensure_site_mode()?;
    let path=expand(&args.path).canonicalize().map_err(path_error)?;
    // Explicit --book-id gives the same stable repeat behavior as batch.
    let mut job=make_job(Entry{book_id:args.book_id.clone().unwrap_or_else(||"manual".into()),
        path:path.to_string_lossy().into_owned(),edition:args.edition,title:args.title,author:args.author,start:args.start,chapters:vec![]},
        Path::new(""),0)?;
    if args.book_id.is_none(){
        let mut bytes=[0u8;8];rand::rngs::OsRng.fill_bytes(&mut bytes);
        job.key=hex::encode(bytes);job.work_id=None;
    }
    let report=run_job(data,&job,args.apply)?;
    println!("{}",serde_json::to_string_pretty(&report).map_err(path_error)?);
    Ok(false)
}

pub fn batch(data:&Path,args:BatchArgs)->Result<bool>{
    ensure_site_mode()?;
    let manifest=expand(&args.manifest).canonicalize().map_err(path_error)?;
    let entries=read_value(&manifest)?;
    let entries=entries.as_array().filter(|a|!a.is_empty()).ok_or("批量清单必须是非空 JSON 数组")?;
    let parent=manifest.parent().ok_or("清单路径无效")?;
    let mut reports=Vec::new();
    let mut failed=false;
    for (index,value) in entries.iter().enumerate(){
        let result=serde_json::from_value::<Entry>(value.clone()).map_err(path_error)
            .and_then(|entry|make_job(entry,parent,(index%4) as u8))
            .and_then(|job|run_job(data,&job,args.apply));
        let mut report=match result{Ok(r)=>r,Err(error)=>{failed=true;json!({"status":"failed","error":error})}};
        report["row"]=json!(index+1);
        reports.push(report);
    }
    println!("{}",serde_json::to_string_pretty(&json!({"mode":if args.apply{"apply"}else{"preview"},"items":reports})).map_err(path_error)?);
    Ok(failed)
}

// The old double-click importer now uses a native Rust prompt. Shell input
// never becomes a command; paths and metadata remain literal data.
fn prompt(label: &str) -> Result<String> {
    print!("{}", label);
    io::stdout().flush().map_err(path_error)?;
    let mut input=String::new();
    if io::stdin().read_line(&mut input).map_err(path_error)? == 0 {
        return Err("输入已结束，未导入任何书籍".into());
    }
    Ok(input.trim().to_owned())
}

pub fn import_interactive(data: &Path) -> Result<bool> {
    ensure_site_mode()?;
    let raw=prompt("书籍文件夹路径：")?;
    let raw=raw.strip_prefix('"').and_then(|s|s.strip_suffix('"')).unwrap_or(&raw);
    if raw.is_empty(){return Err("请填写书籍文件夹路径".into());}
    let source=expand(Path::new(raw)).canonicalize().map_err(path_error)?;
    let mut versions=Vec::new();
    for item in fs::read_dir(source.join("数据")).map_err(path_error)? {
        let item=item.map_err(path_error)?;
        let name=item.file_name().to_string_lossy().into_owned();
        if item.file_type().map_err(path_error)?.is_dir() && re_chapter_id().is_match(&name)
            && !RESERVED_DATA_DIRS.contains(&name.as_str())
            && chapter_names(&item.path()).is_ok_and(|names|!names.is_empty()) {
            versions.push(name);
        }
    }
    versions.sort();
    if versions.is_empty(){return Err("找不到有效译本".into());}
    println!("译本：{}",versions.join(" / "));
    let edition=prompt("只导入一个版本，请输入版本名：")?;
    if !versions.contains(&edition){return Err("版本无效".into());}
    let info=project_info(&source);
    let title=info.get("title").and_then(Value::as_str).filter(|s|!s.is_empty())
        .unwrap_or_else(||source.file_name().and_then(|s|s.to_str()).unwrap_or("未命名"));
    let author=info.get("author").and_then(Value::as_str).unwrap_or("");
    let entered_title=prompt(&format!("正标题 [{}]：",title))?;
    let entered_author=prompt(&format!("作者 [{}]：",author))?;
    let mut job=make_job(Entry{book_id:"manual".into(),path:source.to_string_lossy().into_owned(),
        edition,title:Some(if entered_title.is_empty(){title.to_owned()}else{entered_title}),
        author:Some(if entered_author.is_empty(){author.to_owned()}else{entered_author}),
        start:None,chapters:vec![]},Path::new(""),0)?;
    let mut bytes=[0u8;8];rand::rngs::OsRng.fill_bytes(&mut bytes);
    job.key=hex::encode(bytes);job.work_id=None;
    let preview=run_job(data,&job,false)?;
    println!("{}",serde_json::to_string_pretty(&preview).map_err(path_error)?);
    if !prompt("确认导入未上架副本？输入 y 确认，其余取消：")?.eq_ignore_ascii_case("y") {
        println!("已取消，书库未改动。");
        return Ok(false);
    }
    let report=run_job(data,&job,true)?;
    println!("{}",serde_json::to_string_pretty(&report).map_err(path_error)?);
    println!("已导入独立副本。登录管理员后可以上架。");
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_apply_repeat_and_conflict_do_not_touch_source(){
        let root=tempfile::tempdir().unwrap();
        let source=root.path().join("source");
        fs::create_dir_all(source.join("数据/原文")).unwrap();
        fs::create_dir_all(source.join("数据/V1")).unwrap();
        let orig=source.join("数据/原文/C001.json");
        let tr=source.join("数据/V1/C001.json");
        let original=br#"{"blocks":[{"id":"P001","kind":"paragraph","text":"Original"}]}"#;
        fs::write(&orig,original).unwrap();fs::write(&tr,br#"{"P001":"Translated"}"#).unwrap();
        let entry=Entry{book_id:"sample".into(),path:"source".into(),edition:"V1".into(),
            title:Some("Book".into()),author:None,start:None,chapters:vec!["C001".into()]};
        let job=make_job(entry,root.path(),0).unwrap();
        let data=root.path().join("site");
        assert_eq!(run_job(&data,&job,false).unwrap()["status"],"validated");
        assert!(!data.exists());
        assert_eq!(run_job(&data,&job,true).unwrap()["status"],"imported");
        assert_eq!(run_job(&data,&job,true).unwrap()["status"],"existing");
        let target=data.join("books").join(&job.key).join("book.json");
        let before=fs::read(&target).unwrap();
        assert_eq!(read_value(&target).unwrap()["public"],false);
        fs::write(&tr,br#"{"P001":"CHANGED"}"#).unwrap();
        assert!(run_job(&data,&job,true).is_err());
        assert_eq!(fs::read(&target).unwrap(),before);
        assert_eq!(fs::read(&orig).unwrap(),original);
    }
}
