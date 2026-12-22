//! Read-only compatibility with the reader's version 1/2 contribution bundles.
use crate::chapter::validate_chapter;
use regex::Regex;
use serde::{Deserialize, Deserializer, de::{self, Visitor, MapAccess, SeqAccess}};
use serde_json::{Value, Map, json};
use std::{collections::{HashMap,HashSet},fmt,fs::{self,File},io::Read,path::Path};

const FORMAT:&str="open-book-library/revisions/";
const MAX_PACKAGE:usize=16*1024*1024;
const MAX_IMAGES:usize=8*1024*1024;

struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D:Deserializer<'de>>(d:D)->Result<Self,D::Error>{
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value=Unique;
            fn expecting(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {write!(f,"JSON value")}
            fn visit_bool<E:de::Error>(self,v:bool)->Result<Unique,E>{Ok(Unique(json!(v)))}
            fn visit_i64<E:de::Error>(self,v:i64)->Result<Unique,E>{Ok(Unique(json!(v)))}
            fn visit_u64<E:de::Error>(self,v:u64)->Result<Unique,E>{Ok(Unique(json!(v)))}
            fn visit_f64<E:de::Error>(self,v:f64)->Result<Unique,E>{Ok(Unique(json!(v)))}
            fn visit_str<E:de::Error>(self,v:&str)->Result<Unique,E>{Ok(Unique(json!(v)))}
            fn visit_unit<E:de::Error>(self)->Result<Unique,E>{Ok(Unique(Value::Null))}
            fn visit_none<E:de::Error>(self)->Result<Unique,E>{Ok(Unique(Value::Null))}
            fn visit_seq<A:SeqAccess<'de>>(self,mut a:A)->Result<Unique,A::Error>{
                let mut v=Vec::new();while let Some(Unique(x))=a.next_element::<Unique>()?{v.push(x);}
                Ok(Unique(Value::Array(v)))
            }
            fn visit_map<A:MapAccess<'de>>(self,mut a:A)->Result<Unique,A::Error>{
                let mut v=Map::new();while let Some((key,Unique(x)))=a.next_entry::<String,Unique>()?{
                    if v.insert(key,x).is_some(){return Err(de::Error::custom("JSON 字段重复"));}
                } Ok(Unique(Value::Object(v)))
            }
        }
        d.deserialize_any(V)
    }
}
fn read(path:&Path,cap:Option<usize>)->Result<Value,String>{
    let mut file=File::open(path).map_err(|e|e.to_string())?;
    let mut bytes=Vec::new();
    if let Some(cap)=cap{
        file.take((cap+1) as u64).read_to_end(&mut bytes).map_err(|e|e.to_string())?;
        if bytes.len()>cap{return Err("改稿包超过 16 MiB".into());}
    }else{file.read_to_end(&mut bytes).map_err(|e|e.to_string())?;}
    let Unique(v)=serde_json::from_slice(bytes.strip_prefix(&[0xef,0xbb,0xbf]).unwrap_or(&bytes)).map_err(|e|e.to_string())?;
    Ok(v)
}
fn field<'a>(v:&'a Value,name:&str,max:usize,empty:bool)->Result<&'a str,String>{
    v.get(name).and_then(Value::as_str).filter(|s|s.chars().count()<=max&&(empty||!s.is_empty())).ok_or_else(||format!("改稿包字段无效：{name}"))
}
fn safe(path:&Path,root:&Path)->bool{
    let Ok(rel)=path.strip_prefix(root) else{return false};
    let mut current=root.to_path_buf();
    for c in rel.components(){
        if !matches!(c,std::path::Component::Normal(_)){return false;}
        current.push(c);
        match fs::symlink_metadata(&current){
            Ok(m)=>{if m.file_type().is_symlink()||fs::canonicalize(&current).ok().as_deref()!=Some(current.as_path()){return false;}},
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
            Err(_)=>return false,
        }
    }
    true
}
fn base64(s:&str)->Option<Vec<u8>>{
    let b=s.as_bytes(); if b.len()%4!=0{return None;}
    fn val(b:u8)->Option<u8>{Some(match b{b'A'..=b'Z'=>b-b'A',b'a'..=b'z'=>b-b'a'+26,b'0'..=b'9'=>b-b'0'+52,b'+'=>62,b'/'=>63,_=>return None})}
    let mut out=Vec::with_capacity(b.len()/4*3);
    for (i,c) in b.chunks_exact(4).enumerate(){
        let a=val(c[0])?;let d=val(c[1])?;
        out.push(a<<2|d>>4);
        if c[2]==b'=' {if c[3]!=b'='||i+1!=b.len()/4{return None;}continue;}
        let e=val(c[2])?;out.push(d<<4|e>>2);
        if c[3]==b'=' {if i+1!=b.len()/4{return None;}continue;}
        out.push(e<<6|val(c[3])?);
    } Some(out)
}
fn bitmap(raw:&[u8])->Option<&'static str>{
    if raw.starts_with(b"\x89PNG\r\n\x1a\n"){Some("image/png")}
    else if raw.starts_with(b"\xff\xd8\xff"){Some("image/jpeg")}
    else if raw.starts_with(b"GIF87a")||raw.starts_with(b"GIF89a"){Some("image/gif")}
    else if raw.starts_with(b"RIFF")&&raw.get(8..12)==Some(b"WEBP"){Some("image/webp")}
    else if raw.starts_with(b"BM"){Some("image/bmp")}
    else if raw.get(4..8)==Some(b"ftyp")&&(raw.get(8..12)==Some(b"avif")||raw.get(8..12)==Some(b"avis")){Some("image/avif")}
    else{None}
}
fn status(e:&mut Value,s:&str,reason:&str){
    e["status"]=json!(s);if !reason.is_empty(){e["reason"]=json!(reason);}
}
pub fn run(data:&Path,bundle:&Path)->Result<(Value,u8),String>{
    let payload=read(bundle,Some(MAX_PACKAGE))?;
    let fmt=field(&payload,"format",100000,false)?;
    let v2=fmt==format!("{FORMAT}2");if !v2&&fmt!=format!("{FORMAT}1"){return Err("不支持的改稿包格式".into());}
    let book=&payload["book"];
    let key=field(book,"id",64,false)?;let edition=field(book,"edition",120,false)?;
    let word=Regex::new(r"^[\w-]+$").unwrap();let keys=Regex::new(r"^[a-z0-9-]+$").unwrap();
    if !keys.is_match(key)||!word.is_match(edition){return Err("书号或译本名无效".into());}
    let root=data.canonicalize().map_err(|e|e.to_string())?;
    let folder=root.join("books").join(key);let meta_path=folder.join("book.json");
    if !safe(&meta_path,&root)||!meta_path.is_file(){return Err("找不到对应站内副本，请核对书号".into());}
    let meta=read(&meta_path,None)?;
    if meta["id"]!=key||meta["edition"]!=edition{return Err("书号或底本版次不匹配；不要将改动合到另一译本".into());}
    let changes=payload["changes"].as_array().ok_or("改稿包需要至少一项文字或插图改动")?;
    let empty=vec![];
    let images=if v2{match payload.get("images"){Some(v)=>v.as_array().ok_or("改稿包需要至少一项文字或插图改动")?,None=>&empty}}else{&empty};
    if changes.len()+images.len()==0{return Err("改稿包需要至少一项文字或插图改动".into());}
    if changes.len()+images.len()>10000{return Err("改稿包条目过多".into());}
    let chapters:HashSet<&str>=meta["toc"].as_array().ok_or("目录格式无效")?.iter().filter_map(|i|i["id"].as_str()).collect();
    let mut cache:HashMap<&str,(HashMap<String,Value>,Value)>=HashMap::new();
    let mut used=HashSet::new();let mut result=Vec::new();let mut total=0;
    for (image,items) in [(false,changes),(true,images)]{
        for item in items{
            let cid=field(item,"chapter",128,false)?;let sid=field(item,"id",256,false)?;
            if !used.insert((cid,sid)){return Err(format!("条目重复：{cid}/{sid}"));}
            let mut entry=json!({"chapter":cid,"id":sid,"kind":if image{"image"}else{"text"}});
            if image{
                let original=field(item,"original",255,true)?;let encoded=field(item,"data",(MAX_IMAGES+2)/3*4,false)?;
                let mime=field(item,"mime",32,true)?.to_lowercase().replace("image/jpg","image/jpeg");
                let raw=base64(encoded).ok_or_else(||format!("插图编码无效：{cid}/{sid}"))?;
                total+=raw.len();if total>MAX_IMAGES{return Err("替换图合计超过 8 MiB".into());}
                let actual=bitmap(&raw).filter(|t|mime.is_empty()||*t==mime).ok_or_else(||format!("插图类型无效：{cid}/{sid}"))?;
                entry["previous"]=json!(original);entry["mime"]=json!(actual);entry["size"]=json!(raw.len());
                entry["compatible"]=json!(matches!(actual,"image/png"|"image/jpeg"|"image/gif"|"image/webp"));
            }else{
                entry["previous"]=json!(field(item,"previous",100000,true)?);
                entry["proposed"]=json!(field(item,"text",100000,true)?);
            }
            if !chapters.contains(cid)||!word.is_match(cid){status(&mut entry,"invalid","章节不存在");result.push(entry);continue;}
            if !cache.contains_key(cid){
                let src=folder.join("数据/原文").join(format!("{cid}.json"));
                let tr=folder.join("数据").join(edition).join(format!("{cid}.json"));
                if !safe(&src,&root)||!safe(&tr,&root){return Err("站内副本章节路径异常".into());}
                let source=read(&src,None)?;
                let blocks=source.as_array().or_else(||source["blocks"].as_array()).ok_or("章节原文格式无效")?;
                let mut rows=HashMap::new();for row in blocks{
                    let id=row["id"].as_str().ok_or("段号格式无效")?;
                    rows.insert(id.to_owned(),row.clone());
                }
                let translated=if tr.is_file(){read(&tr,None)?}else{json!({})};
                if !translated.is_object(){return Err("译文格式无效".into());}
                cache.insert(cid,(rows,translated));
            }
            let (blocks,tr)=&cache[cid];
            let Some(row)=blocks.get(sid).filter(|r|if image{r["kind"]=="figure"}else{r["kind"]!="figure"&&r["kind"]!="gap"}) else {
                status(&mut entry,"invalid","段号不存在或不可修改");result.push(entry);continue;
            };
            if image{
                entry["current"]=row.get("image").cloned().unwrap_or(json!(""));
                if entry["previous"]!=entry["current"]{status(&mut entry,"conflict","底本插图已变化");}
                else if entry["compatible"]!=true{status(&mut entry,"preview_only","当前站内插图不支持此格式，请先转为 PNG、JPEG、WebP 或 GIF");}
                else{status(&mut entry,"review","需人工查看替换图");}
            }else{
                entry["current"]=tr.get(sid).cloned().unwrap_or(json!(""));
                let (errors,_)=validate_chapter(&json!([row]),&json!({(sid):entry["proposed"]}),false);
                if let Some(err)=errors.first(){status(&mut entry,"invalid",err);}
                else if entry["proposed"]==entry["current"]{status(&mut entry,"unchanged","");}
                else if entry["previous"]!=entry["current"]{status(&mut entry,"conflict","站内译文已变化");}
                else{status(&mut entry,"ready","");}
            }
            result.push(entry);
        }
    }
    let code=if result.iter().any(|e|e["status"]=="conflict"||e["status"]=="invalid"){2}else{0};
    let mut report=json!({"book":{"id":key,"title":meta["title"],"edition":edition},"items":result});
    if v2&&payload["imagesUnavailable"]==true{report["warnings"]=json!(["导出时无法读取个人插图，此包仅含文字"]);}
    Ok((report,code))
}

#[cfg(test)]
mod tests{
    use super::*;
    fn write_bundle(path:&Path,v:&Value){fs::write(path,serde_json::to_vec(v).unwrap()).unwrap();}
    #[test]
    fn readonly_text_images_and_duplicates(){
        let dir=tempfile::tempdir().unwrap();let data=dir.path();
        let book=data.join("books/test");let src=book.join("数据/原文");let tr=book.join("数据/V1");
        fs::create_dir_all(&src).unwrap();fs::create_dir_all(&tr).unwrap();
        fs::write(book.join("book.json"),r#"{"id":"test","title":"测试","edition":"V1","toc":[{"id":"C001"}]}"#).unwrap();
        fs::write(src.join("C001.json"),r#"[{"id":"p","kind":"paragraph","text":"原文[^1]"},{"id":"f","kind":"figure","image":"x.png"}]"#).unwrap();
        let translation=tr.join("C001.json");fs::write(&translation,r#"{"p":"旧[^1]"}"#).unwrap();
        let old=fs::read(&translation).unwrap();let bundle=data.join("bundle.json");
        fs::write(&bundle,r#"{"format":"open-book-library/revisions/2","book":{"id":"test","edition":"V1"},"changes":[{"chapter":"C001","id":"p","previous":"旧[^1]","text":"新[^1]"}],"images":[{"chapter":"C001","id":"f","original":"x.png","data":"iVBORw0KGgo=","mime":"image/png"}]}"#).unwrap();
        let (report,code)=run(data,&bundle).unwrap();assert_eq!(code,0);assert_eq!(report["items"][0]["status"],"ready");assert_eq!(report["items"][1]["status"],"review");
        assert_eq!(fs::read(&translation).unwrap(),old);
        let valid=read(&bundle,None).unwrap();
        let mut next=valid.clone();next["changes"][0]["previous"]=json!("旧底本[^1]");
        write_bundle(&bundle,&next);let (r,c)=run(data,&bundle).unwrap();assert_eq!(c,2);assert_eq!(r["items"][0]["status"],"conflict");assert_eq!(r["items"][0]["current"],"旧[^1]");
        let mut next=valid.clone();next["format"]=json!("open-book-library/revisions/1");next["changes"][0]["text"]=json!("丢注码");
        write_bundle(&bundle,&next);let (r,c)=run(data,&bundle).unwrap();assert_eq!(c,2);assert_eq!(r["items"].as_array().unwrap().len(),1);assert_eq!(r["items"][0]["status"],"invalid");
        let mut next=valid.clone();next["images"][0]["mime"]=json!("image/bmp");next["images"][0]["data"]=json!("Qk0=");
        write_bundle(&bundle,&next);let (r,c)=run(data,&bundle).unwrap();assert_eq!(c,0);assert_eq!(r["items"][1]["status"],"preview_only");
        next["images"][0]["data"]=json!("PHN2Zy8+");write_bundle(&bundle,&next);assert!(run(data,&bundle).unwrap_err().contains("插图类型无效"));
        let mut next=valid.clone();next["book"]["edition"]=json!("V2");write_bundle(&bundle,&next);assert!(run(data,&bundle).unwrap_err().contains("版次"));
        assert_eq!(fs::read(&translation).unwrap(),old);
        fs::write(&bundle,r#"{"format":"a","format":"b"}"#).unwrap();assert!(run(data,&bundle).unwrap_err().contains("字段重复"));
    }
}
