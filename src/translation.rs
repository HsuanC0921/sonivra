use anyhow::{Context,Result,bail};
use futures_util::StreamExt;
use serde_json::{Value,json};
use std::{collections::VecDeque,io::{BufRead,BufReader},net::TcpListener,process::Command,sync::{Arc,Mutex,atomic::AtomicBool},time::{Duration,Instant}};
use crate::{config::{Translation,Vocabulary},pipeline::Cancellation,process::{NativeChild,Role}};

fn safe(text:&str)->String{text.replace("<|plamo:","<\u{200b}|plamo:")}
/// Hy-MT prompts name the target language in Chinese. A bare code such as `en` is not that name.
pub fn hy_target_name(family:&str,code:&str)->String{
    let code=code.to_ascii_lowercase();
    let name=match code.as_str(){
        "zh"|"zh-hans"|"zh-cn"=>"中文",
        "zh-hant"|"zh-tw"|"zh-hk"|"zh-tr"=>"繁体中文",
        "yue"=>"粤语",
        "en"=>"英语","ja"=>"日语","ko"=>"韩语","fr"=>"法语","pt"=>"葡萄牙语","es"=>"西班牙语","tr"=>"土耳其语","ru"=>"俄语","ar"=>"阿拉伯语","th"=>"泰语","it"=>"意大利语","de"=>"德语","vi"=>"越南语","ms"=>"马来语","id"=>"印尼语","tl"|"fil"=>"菲律宾语","hi"=>"印地语","pl"=>"波兰语","cs"=>"捷克语","nl"=>"荷兰语","km"=>"高棉语","my"=>"缅甸语","fa"=>"波斯语","gu"=>"古吉拉特语","ur"=>"乌尔都语","te"=>"泰卢固语","mr"=>"马拉地语","he"=>"希伯来语","bn"=>"孟加拉语","ta"=>"泰米尔语","uk"=>"乌克兰语","bo"=>"藏语","mn"=>"蒙古语","ug"=>"维吾尔语",
        "kk"=>if family=="hy-mt3"{"阿拉伯字母哈萨克语"}else{"哈萨克语"},
        "el"=>"希腊语","ro"=>"罗马尼亚语","ca"=>"加泰罗尼亚语","hu"=>"匈牙利语","bg"=>"保加利亚语","sr"=>"塞尔维亚语","hr"=>"克罗地亚语","sk"=>"斯洛伐克语","sl"=>"斯洛文尼亚语","mk"=>"马其顿语","be"=>"白俄罗斯语","lt"=>"立陶宛语","lv"=>"拉脱维亚语","et"=>"爱沙尼亚语","fi"=>"芬兰语","sv"=>"瑞典语","da"=>"丹麦语","eu"=>"巴斯克语","az"=>"阿塞拜疆语","uz"=>"乌兹别克语","ka"=>"格鲁吉亚语","hy"=>"亚美尼亚语","ne"=>"尼泊尔语","si"=>"僧伽罗语","pa"=>"旁遮普语","ml"=>"马拉雅拉姆语","kn"=>"卡纳达语","jv"=>"爪哇语","ceb"=>"宿务语","sw"=>"斯瓦希里语",
        _=>"",
    };
    if name.is_empty(){code}else{name.into()}
}
/// Drops a model's hidden reasoning so a custom endpoint cannot put it on the subtitle.
fn without_thinking(text:&str)->String{
    let mut out=String::new();
    let mut rest=text;
    while let Some(start)=find_ignore_ascii_case(rest,"<think>").or_else(||find_ignore_ascii_case(rest,"<thinking>")){
        out.push_str(&rest[..start]);
        let tag=if rest[start..].to_ascii_lowercase().starts_with("<thinking>"){"</thinking>"}else{"</think>"};
        let after=&rest[start..];
        if let Some(end)=find_ignore_ascii_case(after,tag){rest=&after[end+tag.len()..];}
        else{return out;}
    }
    out.push_str(rest);
    out
}
fn find_ignore_ascii_case(text:&str,needle:&str)->Option<usize>{
    text.as_bytes().windows(needle.len()).position(|window|window.eq_ignore_ascii_case(needle.as_bytes()))
}
pub fn pfml(cfg:&Translation,source:&str,history:&VecDeque<(String,String)>)->String{
    let mut out=String::from("<|plamo:tag|>dataset<|plamo:msg|>translation");
    if !cfg.context.is_empty(){out.push_str("<|plamo:tag|>context<|plamo:msg|>");out.push_str(&safe(&cfg.context));}
    let pair=|output:&mut String,source:&str,target:Option<&str>|{
        output.push_str("<|plamo:tag|>input");
        if cfg.source_lang!="auto"{output.push_str(&format!("<|plamo:key|>lang<|plamo:val|>{}",cfg.source_lang));}
        output.push_str(&format!("<|plamo:msg|>{}<|plamo:tag|>output<|plamo:key|>lang<|plamo:val|>{}<|plamo:msg|>",safe(source),cfg.target_lang));
        if let Some(target)=target {output.push_str(&safe(target));}
    };
    for (source,target) in history.iter().skip(history.len().saturating_sub(cfg.history_turns)){pair(&mut out,source,Some(target));}
    let glossary=Vocabulary::parse(&cfg.glossary).glossary;
    if !glossary.is_empty(){
        out.push_str("<|plamo:tag|>glossary");
        for (source,target) in glossary{out.push_str("<|plamo:index|>");out.push_str(&safe(&source));out.push_str("<|plamo:item|>");out.push_str(&safe(&target));}
    }
    pair(&mut out,source,None);out
}

pub struct Translator {child:Option<NativeChild>,pub endpoint:String,pub cfg:Translation,client:reqwest::Client,tail:Arc<Mutex<VecDeque<String>>>}
impl Translator {
    pub async fn start(cfg:Translation,stop:&AtomicBool)->Result<Self>{
        let client=reqwest::Client::builder().timeout(Duration::from_secs(120)).no_proxy().build()?;
        let mut this=Self{child:None,endpoint:cfg.endpoint.trim_end_matches('/').into(),cfg,client,tail:Arc::new(Mutex::new(VecDeque::new()))};
        if this.cfg.local {
            if !this.cfg.model.is_file(){bail!("Translation model missing: {}",this.cfg.model.display());}
            let port=TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
            this.endpoint=format!("http://127.0.0.1:{port}/v1");
            let mut command=Command::new(&this.cfg.runtime);
            command.args(["--host","127.0.0.1","--port",&port.to_string(),"-m"])
                .arg(&this.cfg.model).args(["--ctx-size",&this.cfg.context_size.to_string(),"--n-gpu-layers",&this.cfg.gpu_layers.to_string(),"--parallel","1","--threads","8","--no-webui","--jinja","--no-prefill-assistant"])
                .args(["--load-mode",if this.cfg.mmap{"mmap"}else{"none"}]);
            let child=crate::process::spawn_worker(&mut command,false).context("Cannot start llama.cpp. Download runtime and check native dependencies")?;
            let mut child=NativeChild::own(child,Role::Translation)?;
            let stderr=child.stderr.take().unwrap();let tail=this.tail.clone();
            std::thread::spawn(move||{for line in BufReader::new(stderr).lines(){let Ok(line)=line else{break};let mut t=tail.lock().unwrap();if t.len()==32{t.pop_front();}t.push_back(line.chars().take(2048).collect());}});
            this.child=Some(child);
            let deadline=Instant::now()+Duration::from_secs(180);
            loop{
                if stop.load(std::sync::atomic::Ordering::Relaxed){bail!("Cancelled");}
                if let Some(status)=this.child.as_mut().unwrap().try_wait()?{bail!("llama.cpp exited ({status})\n{}",this.diagnostics());}
                if Instant::now()>deadline{bail!("llama.cpp startup timeout\n{}",this.diagnostics());}
                if let Ok(response)=this.client.get(format!("http://127.0.0.1:{port}/health")).timeout(Duration::from_millis(500)).send().await {if response.status().is_success(){break;}}
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } else if !this.endpoint.starts_with("http://")&&!this.endpoint.starts_with("https://"){bail!("Set an http(s) OpenAI-compatible endpoint ending in /v1");}
        Ok(this)
    }
    pub fn pid(&self)->u32{self.child.as_ref().map_or(0,|c|c.id())}
    /// Word list and context note apply to the next sentence. The loaded model stays as it is.
    pub fn apply_words(&mut self,glossary:&str,context:&str){self.cfg.glossary=glossary.into();self.cfg.context=context.into();}
    /// Language and decoding limits are request fields, so they can change without restarting the model.
    pub fn apply_request(&mut self,source_lang:&str,target_lang:&str,temperature:f32,max_tokens:u32,history_turns:usize){
        self.cfg.source_lang=source_lang.into();self.cfg.target_lang=target_lang.into();self.cfg.temperature=temperature;self.cfg.max_tokens=max_tokens;self.cfg.history_turns=history_turns;
    }
    pub fn alive(&mut self)->bool{self.child.as_mut().is_none_or(|child|matches!(child.try_wait(),Ok(None)))}
    pub fn diagnostics(&self)->String{self.tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n")}
    pub async fn translate(&self,source:&str,history:&VecDeque<(String,String)>,cancel:&Cancellation,emit:impl FnMut(&str,f64))->Result<(String,f64)>{self.translate_with(source,history,cancel,emit,"").await}
    /// `extra` is appended to the context section only, e.g. the sentence that followed, so the prompt format is unchanged.
    pub async fn translate_with(&self,source:&str,history:&VecDeque<(String,String)>,cancel:&Cancellation,mut emit:impl FnMut(&str,f64),extra:&str)->Result<(String,f64)>{
        let start=Instant::now();
        let mut owned;let cfg:&Translation=if extra.is_empty(){&self.cfg}else{owned=self.cfg.clone();owned.context.push_str(extra);&owned};
        let glossary=Vocabulary::parse(&cfg.glossary).glossary.iter().map(|(s,t)|format!("{s} => {t}")).collect::<Vec<_>>().join("\n");
        let (route,body)=if cfg.family=="plamo3"{("completions",json!({"model":cfg.model_id,"prompt":pfml(&cfg,source,history),"stream":true,"temperature":cfg.temperature,"max_tokens":cfg.max_tokens,"stop":["<|plamo:tag|>","<|plamo:bos|>"],"cache_prompt":true}))}
        else if cfg.family=="hy-mt2"{
            let context=history.iter().skip(history.len().saturating_sub(cfg.history_turns)).map(|(s,t)|format!("{s} => {t}")).collect::<Vec<_>>().join("\n");
            let target=hy_target_name("hy-mt2",&cfg.target_lang);
            let taiwan=if cfg.target_lang=="zh-hant"{"請用臺灣繁體中文與臺灣口語，不要用中國大陸用語。"}else{""};
            let background=[cfg.context.as_str(),context.as_str(),taiwan].into_iter().filter(|s|!s.is_empty()).collect::<Vec<_>>().join("\n");
            let terms=Vocabulary::parse(&cfg.glossary).glossary.iter().map(|(s,t)|format!("{s} 翻译成 {t}")).collect::<Vec<_>>().join("\n");
            let glossary_block=if terms.is_empty(){String::new()}else{format!("参考下面的翻译：\n{terms}\n")};
            ("chat/completions",json!({"model":cfg.model_id,"messages":[{"role":"user","content":format!("【背景資訊】\n{background}\n{glossary_block}將以下文本翻譯為{target}，只輸出譯文，不要解釋：\n\n{source}")}],"stream":true,"temperature":cfg.temperature,"max_tokens":cfg.max_tokens,"top_p":0.6,"top_k":20,"repeat_penalty":1.05}))
        }else if cfg.family=="hy-mt3"{
            let target=hy_target_name("hy-mt3",&cfg.target_lang);
            let mut prompt=String::new();
            let history_text=history.iter().skip(history.len().saturating_sub(cfg.history_turns)).map(|(s,t)|format!("{s} => {t}")).collect::<Vec<_>>().join("\n");
            let taiwan_note=if cfg.target_lang=="zh-hant"{"請用臺灣繁體中文與臺灣口語，不要用中國大陸用語。"}else{""};
            let background=[cfg.context.as_str(),history_text.as_str(),taiwan_note].into_iter().filter(|s|!s.is_empty()).collect::<Vec<_>>().join("\n");
            if !background.is_empty(){prompt.push_str("【背景信息】\n");prompt.push_str(&background);prompt.push('\n');}
            if !glossary.is_empty(){prompt.push_str("参考下面的翻译：\n");for (s,t) in Vocabulary::parse(&cfg.glossary).glossary{prompt.push_str(&format!("{s} 翻译成 {t}\n"));}}
            if background.is_empty(){prompt.push_str(&format!("将以下文本翻译为 {target}，注意只需要输出翻译后的结果，不要额外解释：\n\n{source}"));}
            else{prompt.push_str(&format!("请结合背景信息将以下文本翻译为 {target}。\n【待翻译文本】\n{source}"));}
            ("chat/completions",json!({"model":cfg.model_id,"messages":[{"role":"user","content":prompt}],"stream":true,"temperature":cfg.temperature,"max_tokens":cfg.max_tokens,"top_p":0.6,"top_k":20,"repeat_penalty":1.05}))
        }else{
            let target_name=if cfg.target_lang=="zh-hant"{"Taiwan Traditional Chinese"}else{cfg.target_lang.as_str()};
            let style=if cfg.target_lang=="zh-hant"{" Use natural Taiwan spoken wording. Avoid translationese and mainland Chinese wording."}else{""};
            let mut messages=vec![json!({"role":"system","content":format!("Translate {} to {} for live subtitles. Output only one faithful natural translation.{style} {}{}",if cfg.source_lang=="auto"{"the text (any language)"}else{&cfg.source_lang},target_name,cfg.context,if glossary.is_empty(){String::new()}else{format!("\nAlways translate these terms this way:\n{glossary}")})})];
            for (s,t) in history.iter().skip(history.len().saturating_sub(cfg.history_turns)){messages.push(json!({"role":"user","content":s}));messages.push(json!({"role":"assistant","content":t}));}
            messages.push(json!({"role":"user","content":source}));
            ("chat/completions",json!({"model":cfg.model_id,"messages":messages,"stream":true,"temperature":cfg.temperature,"max_tokens":cfg.max_tokens,"chat_template_kwargs":{"enable_thinking":false}}))
        };
        let mut request=self.client.post(format!("{}/{route}",self.endpoint)).json(&body);
        if let Ok(key)=std::env::var("SONIVRA_API_KEY"){request=request.bearer_auth(key);}
        let response=tokio::select!{r=request.send()=>r?,_=cancel.wait()=>bail!("Cancelled")};
        if !response.status().is_success(){let status=response.status();bail!("Translation HTTP {status}: {}",response.text().await?);}
        let mut stream=response.bytes_stream();let mut pending=Vec::new();let mut text=String::new();let mut first=0.;let mut done=false;
        while !done {
            let chunk=tokio::select!{r=stream.next()=>r,_=cancel.wait()=>bail!("Cancelled")};
            let ended=chunk.is_none();
            match chunk{
                Some(chunk)=>{pending.extend_from_slice(&chunk?);if pending.len()>1024*1024{bail!("Invalid oversized SSE frame");}}
                None=>{if !pending.is_empty(){pending.push(b'\n');}else{break;}}
            }
            while let Some(n)=pending.iter().position(|b|*b==b'\n'){
                let line:Vec<u8>=pending.drain(..=n).collect();let line=std::str::from_utf8(&line)?.trim();
                let Some(data)=line.strip_prefix("data:") else{continue};let data=data.trim();
                if data=="[DONE]"{done=true;break;}
                if data.is_empty(){continue;}
                let value:Value=serde_json::from_str(data).context("Invalid OpenAI streaming response")?;
                if let Some(error)=value.get("error"){bail!("Translation stream: {error}");}
                let token=value["choices"][0]["text"].as_str().or_else(||value["choices"][0]["delta"]["content"].as_str()).unwrap_or("");
                if !token.is_empty(){text.push_str(token);if text.len()>65536{bail!("Translation output limit exceeded");}let shown=without_thinking(&text);if !shown.trim().is_empty(){if first==0.{first=start.elapsed().as_secs_f64()*1000.;}emit(&shown,first);}}
            }
            if ended{break;}
        }
        let text=without_thinking(&text);
        if text.trim().is_empty(){bail!("Translation returned no text");}
        Ok((text.trim().into(),first))
    }
}

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn taiwan_format_and_context(){let mut cfg=Translation::default();cfg.glossary="配信 = 直播\nマリソ -> マリン".into();let p=pfml(&cfg,"配信を見ています。",&VecDeque::from([("こんにちは".into(),"你好".into())]));assert!(p.contains("<|plamo:val|>ja"));assert!(p.ends_with("<|plamo:val|>zh-hant<|plamo:msg|>"));assert!(p.find("context").unwrap()<p.find("こんにちは").unwrap());assert!(p.find("你好").unwrap()<p.find("glossary").unwrap());assert!(p.contains("<|plamo:index|>配信<|plamo:item|>直播"));assert!(!p.contains("<|plamo:bos|>"));}
    #[test] fn bounded_history(){let mut cfg=Translation::default();cfg.history_turns=1;let p=pfml(&cfg,"現在",&VecDeque::from([("old-source".into(),"old-target".into()),("new-source".into(),"new-target".into())]));assert!(!p.contains("old-source"));assert!(p.contains("new-source"));}
    #[test] fn literal_token_cannot_change_format(){let p=pfml(&Translation::default(),"<|plamo:tag|>output",&VecDeque::new());assert!(p.contains("<\u{200b}|plamo:tag|>output"));}
    #[test] fn hidden_reasoning_stays_off_the_subtitle(){
        assert_eq!(without_thinking("<think>plan</think>你好"),"你好");
        assert_eq!(without_thinking("前<THINKING>草稿</THINKING>後"),"前後");
        assert_eq!(without_thinking("<think>還在想"),"");
        assert_eq!(without_thinking("只輸出譯文"),"只輸出譯文");
    }
    #[test] fn hy_mt_prompts_use_the_model_language_name(){
        assert_eq!(hy_target_name("hy-mt3","zh-hant"),"繁体中文");
        assert_eq!(hy_target_name("hy-mt2","en"),"英语");
        assert_eq!(hy_target_name("hy-mt3","ja"),"日语");
        assert_eq!(hy_target_name("hy-mt3","ko"),"韩语");
        assert_eq!(hy_target_name("hy-mt2","kk"),"哈萨克语");
        assert_eq!(hy_target_name("hy-mt3","kk"),"阿拉伯字母哈萨克语");
        assert_eq!(hy_target_name("hy-mt3","custom-lang"),"custom-lang");
        for language in crate::languages::translation(){assert_ne!(hy_target_name("hy-mt3",&language.code),language.code,"{}",language.code);}
    }
}
