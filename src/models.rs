use anyhow::{Context,Result,bail};
use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};
use std::{fs::{self,OpenOptions,File},io::{Read,Write},path::{Path,PathBuf},sync::atomic::{AtomicBool,Ordering},time::Duration};
use reqwest::header::{RANGE,CONTENT_RANGE};

#[derive(Clone,Debug,Deserialize,Serialize)]
pub struct Artifact {pub id:String,pub revision:String,pub file:String,pub size:u64,pub sha256:String,pub url:String,pub kind:String,pub architecture:String,pub license:String}
pub fn catalog()->Vec<Artifact>{serde_json::from_str(include_str!("../catalog.json").trim_start_matches('\u{feff}')).expect("checked-in model catalog")}
pub fn runtimes()->Vec<Artifact>{serde_json::from_str(include_str!("../runtimes.json").trim_start_matches('\u{feff}')).expect("checked-in runtime manifest")}
pub fn hash(path:&Path)->Result<String>{let mut file=File::open(path)?;let mut hasher=Sha256::new();let mut buf=[0u8;65536];loop{let n=file.read(&mut buf)?;if n==0{break;}hasher.update(&buf[..n]);}Ok(format!("{:x}",hasher.finalize()))}
fn stamp(meta:&std::fs::Metadata)->u64{meta.modified().ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0,|d|d.as_secs())}
fn cache_path(path:&Path)->PathBuf{let mut name=path.as_os_str().to_os_string();name.push(".sha256");PathBuf::from(name)}
fn read_cache(path:&Path,size:u64,modified:u64)->Option<String>{
    let text=std::fs::read_to_string(cache_path(path)).ok()?;
    let mut parts=text.split_whitespace();
    let cached_size=parts.next()?.parse::<u64>().ok()?;
    let cached_modified=parts.next()?.parse::<u64>().ok()?;
    let digest=parts.next()?.to_string();
    (cached_size==size&&cached_modified==modified&&digest.len()==64).then_some(digest)
}
fn write_cache(path:&Path,size:u64,modified:u64,digest:&str){let _=std::fs::write(cache_path(path),format!("{size} {modified} {digest}\n"));}
/// `Some(false)` when the file is missing, the wrong size, or fails SHA-256. `None` while a matching-size file is still being checked.
pub fn integrity(path:&Path,asset:&Artifact)->Option<bool>{
    use std::{collections::{HashMap,HashSet},sync::{Mutex,OnceLock},time::SystemTime};
    let Ok(meta)=std::fs::metadata(path) else{return Some(false)};
    if meta.len()!=asset.size{return Some(false);}
    let modified=meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let key=(path.to_path_buf(),meta.len(),modified);
    static CACHE:OnceLock<Mutex<HashMap<(PathBuf,u64,SystemTime),bool>>>=OnceLock::new();
    static PENDING:OnceLock<Mutex<HashSet<(PathBuf,u64,SystemTime)>>>=OnceLock::new();
    let cache=CACHE.get_or_init(||Mutex::new(HashMap::new()));
    if let Some(ok)=cache.lock().unwrap().get(&key).copied(){return Some(ok);}
    let modified_secs=stamp(&meta);
    if let Some(digest)=read_cache(path,meta.len(),modified_secs){
        let ok=digest==asset.sha256;
        cache.lock().unwrap().insert(key,ok);
        return Some(ok);
    }
    static RETRY:OnceLock<Mutex<HashMap<(PathBuf,u64,SystemTime),std::time::Instant>>>=OnceLock::new();
    let retry=RETRY.get_or_init(||Mutex::new(HashMap::new()));
    if retry.lock().unwrap().get(&key).is_some_and(|at|at.elapsed()<Duration::from_secs(2)){return None;}
    let pending=PENDING.get_or_init(||Mutex::new(HashSet::new()));
    if pending.lock().unwrap().insert(key.clone()){
        let path=path.to_path_buf();let expect=asset.sha256.clone();let size=meta.len();
        std::thread::spawn(move||{
            match hash(&path){
                Ok(digest)=>{
                    let ok=digest==expect;
                    write_cache(&path,size,modified_secs,&digest);
                    CACHE.get().unwrap().lock().unwrap().insert(key.clone(),ok);
                    RETRY.get().unwrap().lock().unwrap().remove(&key);
                }
                // A locked or unreadable file is not proof the model is damaged. Try again shortly.
                Err(_)=>{RETRY.get_or_init(||Mutex::new(HashMap::new())).lock().unwrap().insert(key.clone(),std::time::Instant::now());}
            }
            PENDING.get().unwrap().lock().unwrap().remove(&key);
        });
    }
    None
}
pub fn download(asset:&Artifact,directory:&Path,cancel:&AtomicBool,mut progress:impl FnMut(u64,u64))->Result<PathBuf>{
    fs::create_dir_all(directory)?;
    let final_path=directory.join(&asset.file);
    if final_path.exists(){
        if hash(&final_path)?==asset.sha256{
            if let Ok(meta)=fs::metadata(&final_path){write_cache(&final_path,meta.len(),stamp(&meta),&asset.sha256);}
            return Ok(final_path);
        }
        let _=fs::remove_file(cache_path(&final_path));
        fs::remove_file(&final_path).with_context(||format!("Cannot replace the damaged file {}",final_path.display()))?;
    }
    let part=directory.join(format!("{}.part",asset.file));
    if let Ok(meta)=fs::metadata(&part){
        if meta.len()==asset.size&&hash(&part)?==asset.sha256{
            fs::rename(&part,&final_path)?;
            if let Ok(meta)=fs::metadata(&final_path){write_cache(&final_path,meta.len(),stamp(&meta),&asset.sha256);}
            return Ok(final_path);
        }
        if meta.len()>=asset.size{let _=fs::remove_file(&part);}
    }
    // The largest catalog model is about 5 GB, so a slow connection needs more than an hour.
    let client=reqwest::blocking::Client::builder().connect_timeout(Duration::from_secs(30)).timeout(Duration::from_secs(6*3600)).build()?;
    let mut last_error=None;
    for _ in 0..3{
        let result=(||->Result<()>{
            let mut offset=fs::metadata(&part).map_or(0,|m|m.len());
            if offset>asset.size{let _=fs::remove_file(&part);offset=0;}
            let mut request=client.get(&asset.url);if offset>0{request=request.header(RANGE,format!("bytes={offset}-"));}
            let response=request.send()?;
            if offset>0&&response.status()==reqwest::StatusCode::RANGE_NOT_SATISFIABLE{
                if fs::metadata(&part).map_or(0,|m|m.len())==asset.size&&hash(&part)?==asset.sha256{return Ok(());}
                let _=fs::remove_file(&part);bail!("The server rejected the resume request");
            }
            let mut response=response.error_for_status()?;
            if offset>0&&response.status()!=reqwest::StatusCode::PARTIAL_CONTENT{offset=0;}
            if offset>0&&!response.headers().get(CONTENT_RANGE).and_then(|h|h.to_str().ok()).unwrap_or("").starts_with(&format!("bytes {offset}-")){bail!("Unexpected resume range");}
            let mut file=OpenOptions::new().create(true).write(true).append(offset>0).truncate(offset==0).open(&part)?;
            progress(offset,asset.size);let mut buffer=[0u8;65536];
            loop{if cancel.load(Ordering::Relaxed){bail!("Cancelled");}let n=response.read(&mut buffer)?;if n==0{break;}file.write_all(&buffer[..n])?;offset+=n as u64;if offset>asset.size{bail!("Download exceeds published size");}progress(offset,asset.size);}
            file.flush()?;if offset!=asset.size{bail!("Incomplete download: {offset}/{}",asset.size);}Ok(())
        })();
        match result{Ok(())=>{last_error=None;break;},Err(e)=>{if cancel.load(Ordering::Relaxed){return Err(e);}last_error=Some(e)}}
    }
    if let Some(error)=last_error{return Err(error);}
    if hash(&part)?!=asset.sha256{let _=fs::remove_file(&part);bail!("Published SHA-256 mismatch for {}. The partial file was removed, so the next try downloads it again.",asset.file);}
    fs::rename(&part,&final_path)?;
    if let Ok(meta)=fs::metadata(&final_path){write_cache(&final_path,meta.len(),stamp(&meta),&asset.sha256);}
    Ok(final_path)
}
pub fn install_runtimes(home:&Path,variant:&str,cancel:&AtomicBool,mut progress:impl FnMut(u64,u64))->Result<()> {
    let assets:Vec<_>=runtimes().into_iter().filter(|a|a.architecture=="speech"||a.architecture==variant).collect();
    let total:u64=assets.iter().map(|a|a.size).sum();
    let mut done=0u64;
    // CUDA needs two archives in the same folder, so each runtime folder is cleared once, before the first archive lands.
    let mut cleared=std::collections::HashSet::new();
    for asset in assets{
        let base=done;
        let archive=download(&asset,&home.join("downloads"),cancel,|got,_|progress(base+got,total))?;
        done+=asset.size;progress(done,total);
        let target=home.join("runtime").join(&asset.architecture);
        if cleared.insert(asset.architecture.clone()){
            if target.exists(){fs::remove_dir_all(&target).with_context(||format!("Cannot replace {}",target.display()))?;}
            fs::create_dir_all(&target)?;
        }
        let mut zip=zip::ZipArchive::new(File::open(&archive)?)?;
        for i in 0..zip.len(){let mut entry=zip.by_index(i)?;let path=entry.enclosed_name().context("Unsafe runtime archive path")?;let dest=target.join(path);if entry.is_dir(){fs::create_dir_all(dest)?;}else{if let Some(parent)=dest.parent(){fs::create_dir_all(parent)?;}std::io::copy(&mut entry,&mut File::create(dest)?)?;}}
    }
    let speech=home.join("runtime/speech/speech.exe");
    let llama=home.join("runtime").join(variant).join("llama-server.exe");
    if !speech.is_file(){bail!("Runtime install finished without {}",speech.display());}
    if !llama.is_file(){bail!("Runtime install finished without {}",llama.display());}
    Ok(())
}
pub fn validate_gguf(path:&Path)->Result<()>{let mut file=File::open(path)?;let mut header=[0u8;8];file.read_exact(&mut header)?;if &header[..4]!=b"GGUF"||u32::from_le_bytes(header[4..8].try_into().unwrap())!=3{bail!("Expected GGUF v3; actual architecture compatibility is checked when loading the runtime");}Ok(())}
#[cfg(test)]mod tests{
    use super::*;
    #[test]fn catalog_is_pinned_and_complete(){let c=catalog();assert_eq!(c.len(),9);let names:std::collections::HashSet<_>=c.iter().map(|m|&m.file).collect();assert_eq!(names.len(),c.len());for m in c{assert_eq!(m.sha256.len(),64);assert_eq!(m.revision.len(),40);assert!(m.size>0);assert!(m.url.starts_with("https://huggingface.co/"));}}
    #[test]fn wrong_size_is_not_treated_as_intact(){let asset=catalog().into_iter().next().unwrap();let path=std::env::temp_dir().join("sonivra-integrity-size.gguf");std::fs::write(&path,b"nope").unwrap();assert_eq!(integrity(&path,&asset),Some(false));let _=std::fs::remove_file(path);}
    #[test]fn matching_cache_confirms_the_published_hash(){
        let path=std::env::temp_dir().join(format!("sonivra-integrity-cache-{}.gguf",std::process::id()));
        std::fs::write(&path,b"cache-check").unwrap();
        let digest=hash(&path).unwrap();
        let meta=std::fs::metadata(&path).unwrap();
        let asset=Artifact{id:"test".into(),revision:"0".repeat(40),file:"cache.gguf".into(),size:meta.len(),sha256:digest.clone(),url:"https://huggingface.co/test".into(),kind:"asr".into(),architecture:"test".into(),license:"MIT".into()};
        write_cache(&path,meta.len(),stamp(&meta),&digest);
        assert_eq!(integrity(&path,&asset),Some(true));
        let _=std::fs::remove_file(cache_path(&path));
        let _=std::fs::remove_file(path);
    }
}
