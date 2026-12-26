//! Loopback page for an OBS browser source. The caption is the same text written to live.txt.
use anyhow::{Context,Result};
use std::{io::{Read,Write},net::{TcpListener,TcpStream},sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}},thread::{self,JoinHandle},time::Duration};

pub struct Server{
    stop:Arc<AtomicBool>,
    caption:Arc<Mutex<String>>,
    frame:Arc<Mutex<Vec<Line>>>,
    style:Arc<Mutex<Style>>,
    pub url:String,
    pub port:u16,
    pub token:String,
    thread:Option<JoinHandle<()>>,
}
#[derive(Clone)]
pub struct Style{
    pub font:String,pub size:u32,pub color:String,pub outline:String,
    pub source_font:String,pub source_size:u32,pub source_color:String,
    pub align:u32,pub outline_width:u32,pub effect:u32,pub source_bold:bool,pub target_bold:bool,pub text_opacity:u32,
    pub gap:u32,pub anchor_top:bool,
}
#[derive(Clone)]
pub struct Line{pub text:String,pub target:bool,pub scale:f32,pub opacity:f32}

impl Server{
    pub fn start(style:Style,token:&str,port:u16)->Result<Self>{
        let listener=bind(port).context("Open the OBS subtitle page")?;
        listener.set_nonblocking(true)?;
        let port=listener.local_addr()?.port();
        let token=clean_token(token).unwrap_or_else(fresh_token);
        let url=format!("http://127.0.0.1:{port}/{token}/");
        let stop=Arc::new(AtomicBool::new(false));
        let caption=Arc::new(Mutex::new(String::new()));
        let frame=Arc::new(Mutex::new(Vec::new()));
        let style=Arc::new(Mutex::new(style));
        let thread={
            let stop=stop.clone();let caption=caption.clone();let frame=frame.clone();let style=style.clone();let token=token.clone();
            thread::spawn(move||serve(listener,token,stop,caption,frame,style))
        };
        Ok(Self{stop,caption,frame,style,url,port,token,thread:Some(thread)})
    }
    pub fn set_caption(&self,text:&str){*self.caption.lock().unwrap()=text.to_string();}
    pub fn set_frame(&self,lines:Vec<Line>){*self.frame.lock().unwrap()=lines;}
    pub fn set_style(&self,style:Style){*self.style.lock().unwrap()=style;}
}
impl Drop for Server{
    fn drop(&mut self){
        self.stop.store(true,Ordering::Release);
        // Unblock accept so the thread can exit.
        let _=TcpStream::connect(("127.0.0.1",self.port));
        if let Some(thread)=self.thread.take(){let _=thread.join();}
    }
}

pub fn fresh_token()->String{format!("{:016x}",token())}
fn clean_token(token:&str)->Option<String>{
    let token=token.trim().to_ascii_lowercase();
    if (8..=64).contains(&token.len())&&token.chars().all(|c|c.is_ascii_hexdigit()){Some(token)}else{None}
}
fn bind(port:u16)->std::io::Result<TcpListener>{
    if port!=0{if let Ok(listener)=TcpListener::bind(("127.0.0.1",port)){return Ok(listener);}}
    TcpListener::bind("127.0.0.1:0")
}
fn token()->u64{
    let nanos=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0,|d|d.as_nanos() as u64);
    nanos^((std::process::id() as u64)<<32)^0x9e3779b97f4a7c15
}

fn serve(listener:TcpListener,token:String,stop:Arc<AtomicBool>,caption:Arc<Mutex<String>>,frame:Arc<Mutex<Vec<Line>>>,style:Arc<Mutex<Style>>){
    while !stop.load(Ordering::Relaxed){
        match listener.accept(){
            Ok((stream,_))=>{let _=handle(stream,&token,&caption,&frame,&style);}
            Err(error) if error.kind()==std::io::ErrorKind::WouldBlock=>thread::sleep(Duration::from_millis(40)),
            Err(_)=>thread::sleep(Duration::from_millis(40)),
        }
    }
}

fn handle(mut stream:TcpStream,token:&str,caption:&Mutex<String>,frame:&Mutex<Vec<Line>>,style:&Mutex<Style>)->Result<()>{
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut buf=Vec::new();
    let mut chunk=[0u8;512];
    while buf.len()<8192{
        let n=stream.read(&mut chunk)?;
        if n==0{break;}
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w|w==b"\r\n\r\n"){break;}
    }
    let request=String::from_utf8_lossy(&buf);
    let path=request.split_whitespace().nth(1).unwrap_or("").split('?').next().unwrap_or("");
    let (status,kind,body)=response(path,token,&caption.lock().unwrap(),&frame.lock().unwrap(),&style.lock().unwrap());
    let reply=format!("HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",body.len());
    stream.write_all(reply.as_bytes())?;
    Ok(())
}

pub fn response(path:&str,token:&str,caption:&str,frame:&[Line],style:&Style)->(&'static str,&'static str,String){
    let root=format!("/{token}/");
    let caption_path=format!("/{token}/caption");
    let frame_path=format!("/{token}/frame");
    let style_path=format!("/{token}/style");
    if path==root||path==format!("/{token}"){
        ("200 OK","text/html; charset=utf-8",page(token))
    }else if path==caption_path{
        ("200 OK","text/plain; charset=utf-8",caption.to_string())
    }else if path==frame_path{
        ("200 OK","application/json; charset=utf-8",frame_json(frame))
    }else if path==style_path{
        ("200 OK","application/json; charset=utf-8",style_json(style))
    }else{
        ("404 Not Found","text/plain; charset=utf-8","Not found".into())
    }
}

fn page(token:&str)->String{
    format!("<!doctype html><html><head><meta charset=\"utf-8\"><style>html,body{{margin:0;height:100%;background:transparent;overflow:hidden}}#c{{box-sizing:border-box;width:100%;height:100%;padding:12px 18px;white-space:pre-wrap;overflow-wrap:anywhere;display:flex;flex-direction:column}}.l{{margin:0;overflow-wrap:anywhere}}</style></head><body><div id=\"c\"></div><script>function edge(effect,width,outline){{if(effect==0)return 'none';const w=Math.max(1,width||2);if(effect==2)return w+'px '+w+'px '+w+'px '+outline;return '-'+w+'px -'+w+'px 0 '+outline+','+w+'px -'+w+'px 0 '+outline+',-'+w+'px '+w+'px 0 '+outline+','+w+'px '+w+'px 0 '+outline}}function paint(el,text,font,size,color,bold,style){{el.textContent=text;el.style.font=(bold?'700 ':'600 ')+size+'px \"'+font+'\",sans-serif';el.style.color=color;el.style.textShadow=style.effect==3?'none':edge(style.effect,style.outlineWidth,style.outline);el.style.background=style.effect==3?style.outline:'transparent';el.style.display=style.effect==3?'inline-block':'block';el.style.padding=style.effect==3?'0.08em 0.35em':'0'}}async function tick(){{try{{const s=await (await fetch('/{token}/style')).json();const f=await (await fetch('/{token}/frame')).json();const c=document.getElementById('c');c.style.textAlign=s.align==0?'left':s.align==2?'right':'center';c.style.opacity=(s.opacity||100)/100;c.style.gap=(s.gap||0)+'px';c.replaceChildren();for(const line of f.lines||[]){{const el=document.createElement('div');el.className='l';const target=!!line.target;const scale=line.scale>0?line.scale:1;paint(el,line.text||'',target?s.font:s.sourceFont,(target?s.size:s.sourceSize)*scale,target?s.color:s.sourceColor,target?s.targetBold:s.sourceBold,s);el.style.opacity=line.opacity==null?1:line.opacity;c.appendChild(el)}}c.style.justifyContent=s.anchor&&c.scrollHeight<=c.clientHeight?'flex-start':'flex-end';}}catch(e){{}}setTimeout(tick,200)}}tick()</script></body></html>")
}
fn css(value:&str)->String{value.chars().filter(|c|!c.is_control()&&!matches!(c,'"'|'\\'|'\''|'<'|'>')).take(80).collect()}
fn json_str(value:&str)->String{
    let mut out=String::from("\"");
    for c in value.chars(){match c{'"'=>out.push_str("\\\""),'\\'=>out.push_str("\\\\"),'\n'=>out.push_str("\\n"),'\r'=>out.push_str("\\r"),c if c.is_control()=>out.push_str(&format!("\\u{:04x}",c as u32)),c=>out.push(c)}}
    out.push('"');out
}
fn style_json(style:&Style)->String{
    format!("{{\"font\":{},\"size\":{},\"color\":{},\"outline\":{},\"sourceFont\":{},\"sourceSize\":{},\"sourceColor\":{},\"align\":{},\"outlineWidth\":{},\"effect\":{},\"sourceBold\":{},\"targetBold\":{},\"opacity\":{},\"gap\":{},\"anchor\":{}}}",json_str(&css(&style.font)),style.size.clamp(12,72),json_str(&css(&style.color)),json_str(&css(&style.outline)),json_str(&css(&style.source_font)),style.source_size.clamp(12,72),json_str(&css(&style.source_color)),style.align.min(2),style.outline_width.clamp(1,4),style.effect.min(3),style.source_bold,style.target_bold,style.text_opacity.clamp(20,100),style.gap.min(48),style.anchor_top)
}
fn frame_json(frame:&[Line])->String{
    let lines=frame.iter().map(|line|format!("{{\"text\":{},\"target\":{},\"scale\":{},\"opacity\":{}}}",json_str(&line.text),line.target,line.scale.clamp(0.4,1.2),line.opacity.clamp(0.2,1.))).collect::<Vec<_>>().join(",");
    format!("{{\"lines\":[{lines}]}}")
}

#[cfg(test)]
mod tests{
    use super::*;
    fn style()->Style{Style{font:"Microsoft JhengHei UI".into(),size:30,color:"#FFF3CF".into(),outline:"#000000".into(),source_font:"Yu Gothic UI".into(),source_size:23,source_color:"#E9EEF4".into(),align:1,outline_width:2,effect:1,source_bold:false,target_bold:true,text_opacity:100,gap:6,anchor_top:false}}
    #[test]
    fn only_the_token_path_returns_the_caption(){
        let style=style();
        let frame=[Line{text:"譯文".into(),target:true,scale:1.,opacity:1.}];
        assert_eq!(response("/secret/caption","secret","譯文",&frame,&style).2,"譯文");
        assert_eq!(response("/other/caption","secret","譯文",&frame,&style).0,"404 Not Found");
        assert!(response("/secret/","secret","",&frame,&style).2.contains("fetch('/secret/frame')"));
        assert!(response("/secret/","secret","",&frame,&style).2.contains("fetch('/secret/style')"));
        assert!(response("/secret/","secret","",&frame,&style).2.contains("line.scale"));
        assert!(response("/secret/style","secret","",&frame,&style).2.contains("\"sourceFont\":\"Yu Gothic UI\""));
        assert!(response("/secret/style","secret","",&frame,&style).2.contains("\"outlineWidth\":2"));
        assert!(response("/secret/style","secret","",&frame,&style).2.contains("\"gap\":6"));
        assert!(response("/secret/","secret","",&frame,&style).2.contains("justifyContent"));
        assert!(response("/secret/","secret","",&frame,&style).2.contains("overflow-wrap:anywhere"));
        assert!(response("/secret/frame","secret","",&frame,&style).2.contains("\"text\":\"譯文\""));
        let named=Style{font:"微軟正黑體".into(),..style.clone()};
        assert!(response("/secret/style","secret","",&[],&named).2.contains("微軟正黑體"));
        let unsafe_name=Style{font:"Face\"injected".into(),..style};
        assert!(response("/secret/style","secret","",&[],&unsafe_name).2.contains("\"font\":\"Faceinjected\""));
    }
    #[test]
    fn loopback_page_returns_the_current_caption(){
        let server=Server::start(style(),"abcd1234abcd1234",0).unwrap();
        assert!(server.url.contains("/abcd1234abcd1234/"));
        server.set_caption("你好");
        let url=server.url.trim_start_matches("http://");
        let (host,path)=url.split_once('/').unwrap();
        let mut stream=std::net::TcpStream::connect(host).unwrap();
        use std::io::{Read,Write};
        write!(stream,"GET /{path}caption HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        let mut body=String::new();
        stream.read_to_string(&mut body).unwrap();
        assert!(body.contains("200 OK"),"{body}");
        assert!(body.ends_with("你好"),"{body}");
        let port=server.port;let token=server.token.clone();drop(server);
        let again=Server::start(style(),&token,port).unwrap();
        assert_eq!(again.port,port);assert_eq!(again.token,token);
    }
}
