use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{fs, path::{Path, PathBuf}};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub english: bool,
    pub ui_language: String,
    pub gpu_reserve_mb: u32,
    /// Recommendation preset: 0 balanced, 1 latency, 2 quality, 3 memory.
    pub preference: i32,
    /// Model files that loaded successfully on this machine.
    pub verified_models: Vec<String>,
    pub audio: Audio,
    pub asr: Asr,
    pub translation: Translation,
    pub subtitles: Subtitles,
    /// Start listening as soon as Sonivra opens (when setup is complete).
    pub autostart: bool,
    /// Open Sonivra when the user signs in to Windows.
    pub launch_at_login: bool,
    pub transcript: Transcript,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transcript {
    /// Lines kept in memory for scrollback and the log page.
    pub keep_lines: u32,
    /// Append every finished line to a text file under `<home>/transcripts`.
    pub save_files: bool,
    /// Keep `<home>/transcripts/live.txt` equal to the subtitle on screen, for an OBS text source.
    pub live_file: bool,
    /// Loopback port of the OBS browser source. 0 means it has not been assigned yet.
    pub obs_port: u16,
    /// Path token of the OBS browser source, so the URL stays the same across restarts.
    pub obs_token: String,
}
impl Default for Transcript { fn default() -> Self { Self { keep_lines:2000, save_files:false, live_file:false, obs_port:0, obs_token:String::new() } } }
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Audio {
    pub device: String,
    /// Capture only this program (executable name, e.g. `chrome.exe`) instead of the whole output device. Empty means the device.
    pub process: String,
    /// Also listen to a microphone and mix it into the captured sound.
    pub mix_mic: bool,
    /// Microphone mixed into the source. Empty means the default microphone.
    pub mic_device: String,
    /// Write the sound that is recognized to a WAV file in `transcripts`.
    pub record: bool,
    /// Where recordings go. Set by the app at start, never stored.
    #[serde(skip)]
    pub record_dir: PathBuf,
    pub microphone: bool,
    /// Recognize and show a sentence after a short pause, and update the same line if speech continues.
    pub early: bool,
    pub threshold: f32,
    pub silence_ms: u32,
    pub min_speech_ms: u32,
    pub max_segment_ms: u32,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asr {
    pub runtime: PathBuf,
    pub model: PathBuf,
    pub device: String,
    pub language: String,
    pub prompt: String,
    pub threads: u32,
    pub timeout_s: u64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Translation {
    pub enabled: bool,
    pub local: bool,
    pub family: String,
    pub runtime: PathBuf,
    pub model: PathBuf,
    pub endpoint: String,
    pub model_id: String,
    pub source_lang: String,
    pub target_lang: String,
    pub gpu_layers: i32,
    pub mmap: bool,
    pub context_size: u32,
    pub history_turns: usize,
    pub max_tokens: u32,
    pub temperature: f32,
    pub debounce_ms: u32,
    /// After the next sentence arrives and the translator is idle, translate the previous sentence again with it as context.
    pub refine: bool,
    /// Also translate the provisional text while a sentence is being spoken (uses idle translator time only).
    pub interim: bool,
    pub context: String,
    pub glossary: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Subtitles {
    pub enabled: bool,
    pub locked: bool,
    pub click_through: bool,
    pub source_font: String,
    pub font: String,
    pub font_size: u32,
    pub opacity: u32,
    pub hold_ms: u32,
    pub width: u32,
    pub height: u32,
    /// Physical screen position. Off-screen values are corrected at startup and when monitors change.
    pub x: i32,
    pub y: i32,
    pub spacing: u32,
    /// 0 none, 1 outline, 2 shadow, 3 band behind the text
    pub effect: u32,
    pub show_source: bool,
    pub show_translation: bool,
    /// Earlier lines kept above the current one, older ones dimmer (0..=3, or FILL_HISTORY to fill the window).
    pub history: u32,
    /// Earlier lines show 0 translation, 1 original, 2 both.
    pub history_mode: u32,
    /// Show provisional recognition while a sentence is still being spoken.
    pub interim: bool,
    /// Show the translation above the original.
    pub translation_first: bool,
    /// `#RRGGBB` colours.
    pub source_color: String,
    pub target_color: String,
    pub background_color: String,
    /// Original text size relative to the translation, in percent (40..=100).
    pub source_scale: u32,
    /// 0 left, 1 center, 2 right
    pub align: u32,
    /// Outline thickness 1..=4
    pub outline: u32,
    pub source_bold: bool,
    pub target_bold: bool,
    /// Background hugs the text instead of spanning the window.
    pub fit_text: bool,
    pub radius: u32,
    /// Top bar while unlocked: 0 always, 1 on hover, 2 hidden.
    pub bar: u32,
    /// Text sits at the top of the window instead of the bottom.
    pub anchor_top: bool,
    /// Text opacity in percent (20..=100).
    pub text_opacity: u32,
    /// Outline and shadow colour.
    pub outline_color: String,
    /// Info messages (paused, no sound) on the locked window. Errors always show.
    pub show_status: bool,
}
/// The user's word list (stored in `translation.glossary`), one entry per line:
/// `原文 = 譯文` fixes the translation and helps recognition, `誤 -> 正` replaces a misrecognition,
/// and a bare term only helps recognition. `#` starts a comment. `=>` from older lists still works.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vocabulary { pub terms: Vec<String>, pub glossary: Vec<(String,String)>, pub fixes: Vec<(String,String)> }
impl Vocabulary {
    pub fn parse(text:&str)->Self{
        let mut v=Self::default();
        for line in text.lines(){
            // `#` starts a comment only at the start of a line or after a space, so a term like C# survives.
            let cut=line.char_indices().find(|&(i,c)|c=='#'&&(i==0||line[..i].ends_with(char::is_whitespace))).map_or(line.len(),|(i,_)|i);
            let line=line[..cut].trim();if line.is_empty(){continue;}
            let pair=|sep:&[&str]|sep.iter().find_map(|s|line.split_once(s)).map(|(a,b)|(a.trim().to_string(),b.trim().to_string())).filter(|(a,b)|!a.is_empty()&&!b.is_empty());
            if let Some((wrong,right))=pair(&["->","→"]){v.terms.push(right.clone());v.fixes.push((wrong,right));}
            else if let Some((source,target))=pair(&["=>","=","＝"]){v.terms.push(source.clone());v.glossary.push((source,target));}
            // A line with a separator but an empty side is still being typed, so it is not a term.
            else if !["->","→","=>","=","＝"].iter().any(|s|line.contains(s)){v.terms.push(line.to_string());}
        }
        v.terms.dedup();v
    }
    /// Applies the replacements to recognized text.
    /// One pass over the text, so a replacement is never matched again by a later rule, and text that already reads right is left alone.
    pub fn fix(&self,text:&str)->String{
        let mut out=String::with_capacity(text.len());let mut i=0;
        while i<text.len(){
            let rest=&text[i..];
            match self.fixes.iter().find(|(wrong,right)|rest.starts_with(wrong.as_str())&&!rest.starts_with(right.as_str())){
                Some((wrong,right))=>{out.push_str(right);i+=wrong.len();}
                None=>{let c=rest.chars().next().unwrap();out.push(c);i+=c.len_utf8();}
            }
        }
        out
    }
}
/// History setting that sends this many lines and lets the window height decide how many show.
pub const FILL_HISTORY:u32=300;
fn language_tag(lang:&str)->bool{!lang.is_empty()&&lang.chars().all(|c|c.is_ascii_alphanumeric()||c=='-')}
fn clip(text:&str,max:usize)->String{text.chars().take(max).collect()}
/// Parses `#RRGGBB`.
pub fn parse_color(text:&str)->Option<[u8;3]>{
    let hex=text.strip_prefix('#')?;if hex.len()!=6{return None;}
    let v=u32::from_str_radix(hex,16).ok()?;Some([(v>>16) as u8,(v>>8) as u8,v as u8])
}
impl Default for Audio { fn default() -> Self { Self { device: String::new(), process: String::new(), mix_mic:false, mic_device:String::new(), record:false, record_dir:PathBuf::new(), microphone:false, early:true, threshold:0.003, silence_ms:450, min_speech_ms:100, max_segment_ms:8000 } } }
impl Default for Asr { fn default() -> Self { Self { runtime:"runtime/speech/speech.exe".into(), model:"models/Haas-629M-ja-v1.5-Q8_0.gguf".into(), device:"Vulkan0".into(), language:"ja".into(), prompt:String::new(), threads:8, timeout_s:120 } } }
/// Built-in translation notes. A saved note is replaced only while it still matches one of these.
pub fn stock_context(target:&str)->&'static str{match target{
    "zh-hant"|"zh-tw"|"zh"=>"即時對話字幕。使用臺灣自然口語，保留原意、語氣、猶豫、重複與未完句，避免文言、翻譯腔、逐字硬譯與過度壓縮。",
    "zh-hans"=>"实时对话字幕。使用自然口语，保留原意、语气、犹豫、重复与未完句，避免文言、翻译腔、逐字硬译与过度压缩。",
    "ja"=>"リアルタイムの会話字幕。自然な話し言葉で、意味・口調・ためらい・繰り返し・言いかけを残す。文語や直訳、過度な要約は避ける。",
    _=>"Live conversation subtitles. Use natural spoken wording and keep the meaning, tone, hesitations, repetitions and unfinished sentences. Avoid stiff, word-for-word or overly shortened wording.",
}}
pub fn is_stock_context(text:&str)->bool{
    const OLD:&str="即時對話字幕。使用臺灣自然口語，保留原意、語氣、猶豫、重複與未完句，避免文言與過度壓縮。";
    text==OLD||["zh-hant","zh-hans","ja","en"].iter().any(|lang|text==stock_context(lang))
}
impl Default for Translation { fn default() -> Self { Self { enabled:true, local:true, family:"plamo3".into(), runtime:"runtime/llama/llama-server.exe".into(), model:"models/plamo-3-translate-8b-Q4_K_M.gguf".into(), endpoint:String::new(), model_id:"sonivra-translate".into(), source_lang:"ja".into(), target_lang:"zh-hant".into(), gpu_layers:99, mmap:true, context_size:4096, history_turns:4, max_tokens:256, temperature:0.0, debounce_ms:0,refine:false,interim:false, context:stock_context("zh-hant").into(), glossary:String::new() } } }
impl Default for Subtitles { fn default() -> Self { Self { enabled:true, locked:false, click_through:true, source_font:"Yu Gothic UI".into(), font:"Microsoft JhengHei UI".into(), font_size:30, opacity:45, hold_ms:8000, width:960, height:280, x:i32::MIN, y:i32::MIN, spacing:6, effect:1, show_source:true, show_translation:true, history:FILL_HISTORY, history_mode:0, interim:true, translation_first:true, source_color:"#E9EEF4".into(), target_color:"#FFF3CF".into(), background_color:"#05080C".into(), source_scale:78, align:1, outline:2, source_bold:false, target_bold:true, fit_text:false, radius:8,bar:0,anchor_top:false,text_opacity:100,outline_color:"#000000".into(),show_status:true } } }
impl Default for Config { fn default() -> Self { Self {english:false,ui_language:String::new(),gpu_reserve_mb:0,preference:0,verified_models:Vec::new(),audio:Audio::default(),asr:Asr::default(),translation:Translation::default(),subtitles:Subtitles::default(),autostart:false,launch_at_login:false,transcript:Transcript::default()} } }
fn sidecar(path:&Path,suffix:&str)->PathBuf{let mut name=path.as_os_str().to_os_string();name.push(suffix);PathBuf::from(name)}
fn parse_config(path:&Path)->Result<Config>{
    let mut value:Config=toml::from_str(&fs::read_to_string(path)?)?;
    // 0.1.0 opened a 190 px overlay, which clipped the current line once history was kept.
    if value.subtitles.width==960 && value.subtitles.height==190 { value.subtitles.height=280; }
    // A built-in note follows the target language. A note the user edited is left alone.
    if is_stock_context(&value.translation.context){value.translation.context=stock_context(&value.translation.target_lang).into();}
    value.repair();
    value.validate()?; Ok(value)
}
#[derive(Clone, Debug)]
pub enum Recovery {
    /// The previous copy was restored. The unreadable file was kept at this path.
    Restored(PathBuf),
    /// Nothing usable remained, so Sonivra started from defaults. The unreadable file was kept at this path.
    Defaults(PathBuf),
}
impl Config {
    pub fn load(path:&Path) -> Result<Self> { Ok(Self::open(path)?.0) }
    /// Opens settings. A missing file uses defaults. An unreadable file is kept aside, and the last good copy is restored when there is one.
    pub fn open(path:&Path)->Result<(Self,Option<Recovery>)>{
        let bak=sidecar(path,".bak");
        let tmp=sidecar(path,".tmp");
        if !path.exists(){
            // A crash between renaming the old file aside and putting the new one in place leaves the finished temp file.
            if let Ok(cfg)=parse_config(&tmp){
                if fs::rename(&tmp,path).is_err(){let _=fs::copy(&tmp,path);}
                let _=fs::remove_file(&tmp);
                return Ok((cfg,None));
            }
            if let Ok(cfg)=parse_config(&bak){let _=fs::copy(&bak,path);return Ok((cfg,Some(Recovery::Restored(bak))));}
            return Ok((Self::default(),None));
        }
        match parse_config(path){
            Ok(cfg)=>Ok((cfg,None)),
            Err(_)=>{
                let bad=sidecar(path,".bad");
                let _=fs::remove_file(&bad);
                if fs::rename(path,&bad).is_err(){let _=fs::copy(path,&bad);let _=fs::remove_file(path);}
                if let Ok(cfg)=parse_config(&bak){
                    let _=fs::copy(&bak,path);
                    return Ok((cfg,Some(Recovery::Restored(bad))));
                }
                Ok((Self::default(),Some(Recovery::Defaults(bad))))
            }
        }
    }
    /// Brings a hand-edited or older file back into the ranges the app can run with, so one bad value does not block startup.
    pub fn repair(&mut self){
        let defaults=Self::default();
        if !self.audio.threshold.is_finite()||!(0.0001..=0.5).contains(&self.audio.threshold){self.audio.threshold=defaults.audio.threshold;}
        self.audio.silence_ms=self.audio.silence_ms.clamp(50,3000);
        self.audio.min_speech_ms=self.audio.min_speech_ms.clamp(50,5000);
        self.audio.max_segment_ms=self.audio.max_segment_ms.clamp(1000,30000);
        if self.audio.min_speech_ms>self.audio.max_segment_ms{self.audio.min_speech_ms=self.audio.max_segment_ms;}
        if self.audio.process.len()>260||self.audio.process.contains(['\\','/']){self.audio.process.clear();}
        self.asr.threads=self.asr.threads.clamp(1,32);
        self.asr.timeout_s=self.asr.timeout_s.clamp(5,600);
        if !language_tag(&self.asr.language){self.asr.language=defaults.asr.language;}
        self.asr.prompt=clip(&self.asr.prompt,4096);
        if !language_tag(&self.translation.source_lang){self.translation.source_lang=defaults.translation.source_lang;}
        if !language_tag(&self.translation.target_lang){self.translation.target_lang=defaults.translation.target_lang.clone();}
        if self.translation.family=="plamo3"&&self.translation.target_lang=="auto"{self.translation.target_lang=defaults.translation.target_lang;}
        // Only an unknown format is inferred. A format the user already chose stays as saved.
        if self.translation.local&&!matches!(self.translation.family.as_str(),"plamo3"|"hy-mt2"|"hy-mt3"|"chat"){
            let model=self.translation.model.to_string_lossy().to_lowercase();
            self.translation.family=if model.contains("plamo"){"plamo3"}else if model.contains("hy-mt3"){"hy-mt3"}else if model.contains("hy-mt"){"hy-mt2"}else{"chat"}.into();
        }
        // The Hy-MT menu does not separate Hy-MT2 from Hy-MT3, so a named file decides the prompt.
        if self.translation.local&&matches!(self.translation.family.as_str(),"hy-mt2"|"hy-mt3"){
            let model=self.translation.model.to_string_lossy().to_lowercase();
            if model.contains("hy-mt3"){self.translation.family="hy-mt3".into();}
            else if model.contains("hy-mt"){self.translation.family="hy-mt2".into();}
        }
        self.translation.history_turns=self.translation.history_turns.min(16);
        self.translation.context_size=self.translation.context_size.clamp(512,32768);
        self.translation.max_tokens=self.translation.max_tokens.clamp(1,2048);
        if !self.translation.temperature.is_finite(){self.translation.temperature=defaults.translation.temperature;}
        self.translation.temperature=self.translation.temperature.clamp(0.0,2.0);
        self.translation.debounce_ms=self.translation.debounce_ms.min(1000);
        self.translation.gpu_layers=self.translation.gpu_layers.clamp(-1,999);
        self.translation.context=clip(&self.translation.context,8192);
        self.translation.glossary=clip(&self.translation.glossary,8192);
        if self.translation.enabled&&!self.translation.local&&self.translation.endpoint.trim().is_empty(){self.translation.local=true;}
        self.gpu_reserve_mb=self.gpu_reserve_mb.min(65536);
        self.preference=self.preference.clamp(0,3);
        self.subtitles.font_size=self.subtitles.font_size.clamp(12,72);
        self.subtitles.opacity=self.subtitles.opacity.min(100);
        self.subtitles.width=self.subtitles.width.clamp(320,3840);
        self.subtitles.height=self.subtitles.height.clamp(80,1600);
        self.subtitles.spacing=self.subtitles.spacing.min(48);
        self.subtitles.effect=self.subtitles.effect.min(3);
        if self.subtitles.history>3{self.subtitles.history=FILL_HISTORY;}
        self.subtitles.history_mode=self.subtitles.history_mode.min(2);
        self.subtitles.bar=self.subtitles.bar.min(2);
        self.subtitles.text_opacity=self.subtitles.text_opacity.clamp(20,100);
        self.subtitles.source_scale=self.subtitles.source_scale.clamp(40,100);
        self.subtitles.align=self.subtitles.align.min(2);
        self.subtitles.outline=self.subtitles.outline.clamp(1,4);
        self.subtitles.radius=self.subtitles.radius.min(24);
        self.subtitles.hold_ms=self.subtitles.hold_ms.min(60_000);
        for (slot,fallback) in [(&mut self.subtitles.source_color,&defaults.subtitles.source_color),(&mut self.subtitles.target_color,&defaults.subtitles.target_color),(&mut self.subtitles.background_color,&defaults.subtitles.background_color),(&mut self.subtitles.outline_color,&defaults.subtitles.outline_color)]{
            if parse_color(slot).is_none(){*slot=fallback.clone();}
        }
        self.transcript.keep_lines=self.transcript.keep_lines.clamp(100,100_000);
        if !self.transcript.obs_token.is_empty()&&(self.transcript.obs_token.len()<8||self.transcript.obs_token.len()>64||!self.transcript.obs_token.chars().all(|c|c.is_ascii_hexdigit())){self.transcript.obs_token.clear();}
        self.transcript.obs_token=self.transcript.obs_token.to_ascii_lowercase();
    }
    pub fn validate(&self) -> Result<()> {
        if self.audio.process.len()>260||self.audio.process.contains(['\\','/']) { bail!("Program name must be an executable file name"); }
        if !language_tag(&self.asr.language) { bail!("Invalid language tag"); }
        if !self.audio.threshold.is_finite() || !(0.0001..=0.5).contains(&self.audio.threshold) { bail!("VAD threshold must be between 0.0001 and 0.5"); }
        if !(50..=3000).contains(&self.audio.silence_ms) || !(50..=5000).contains(&self.audio.min_speech_ms) || !(1000..=30000).contains(&self.audio.max_segment_ms) || self.audio.min_speech_ms > self.audio.max_segment_ms { bail!("Invalid speech segmentation durations"); }
        if self.translation.history_turns>16 || !(512..=32768).contains(&self.translation.context_size) || !(1..=2048).contains(&self.translation.max_tokens) { bail!("Context/history/token limits exceeded"); }
        if !self.translation.temperature.is_finite()||!(0.0..=2.0).contains(&self.translation.temperature)||self.translation.debounce_ms>1000{bail!("Invalid temperature or translation debounce");}
        if self.translation.family=="plamo3"&&self.translation.target_lang=="auto"{bail!("PLaMo requires a concrete target language, for example zh-hant");}
        if self.translation.context.chars().count()>8192||self.translation.glossary.chars().count()>8192||self.asr.prompt.chars().count()>4096{bail!("Context, glossary or vocabulary hints exceed the bounded text budget");}
        for lang in [&self.translation.source_lang,&self.translation.target_lang] { if !language_tag(lang) { bail!("Invalid language tag"); } }
        if !(1..=32).contains(&self.asr.threads) || !(5..=600).contains(&self.asr.timeout_s) { bail!("Invalid ASR threads or timeout"); }
        if self.translation.gpu_layers < -1 || self.translation.gpu_layers > 999 { bail!("GPU layers must be between -1 and 999"); }
        if !(0..=3).contains(&self.preference) { bail!("Preference must be between 0 and 3"); }
        if self.translation.enabled && !self.translation.local && self.translation.endpoint.trim().is_empty() { bail!("External translation needs a service URL"); }
        if !(12..=72).contains(&self.subtitles.font_size) || self.subtitles.opacity>100 || !(320..=3840).contains(&self.subtitles.width) || !(80..=1600).contains(&self.subtitles.height) || self.subtitles.spacing>48 || self.subtitles.effect>3 || self.subtitles.history>FILL_HISTORY || self.subtitles.history_mode>2 || self.subtitles.bar>2 || !(20..=100).contains(&self.subtitles.text_opacity) || parse_color(&self.subtitles.outline_color).is_none() || !(100..=100_000).contains(&self.transcript.keep_lines) || !(40..=100).contains(&self.subtitles.source_scale) || self.subtitles.align>2 || !(1..=4).contains(&self.subtitles.outline) || self.subtitles.radius>24 || [&self.subtitles.source_color,&self.subtitles.target_color,&self.subtitles.background_color].iter().any(|c|parse_color(c).is_none()) { bail!("Invalid subtitle font, opacity or size"); }
        Ok(())
    }
    pub fn save(&self,path:&Path) -> Result<()> {
        self.validate()?;
        if let Some(parent)=path.parent() {fs::create_dir_all(parent)?;}
        let tmp=sidecar(path,".tmp");
        let bak=sidecar(path,".bak");
        {
            let mut file=fs::File::create(&tmp)?;
            use std::io::Write;
            file.write_all(toml::to_string_pretty(self)?.as_bytes())?;
            file.sync_all()?;
        }
        // Keep the previous file until the new one is in place, so a crash mid-save does not leave an empty config.
        if path.exists(){
            let _=fs::remove_file(&bak);
            fs::rename(path,&bak)?;
        }
        if let Err(error)=fs::rename(&tmp,path){
            if bak.exists()&&!path.exists(){let _=fs::rename(&bak,path);}
            return Err(error.into());
        }
        Ok(())
    }
    pub fn resolve(&mut self, base:&Path) {
        for path in [&mut self.asr.runtime,&mut self.asr.model,&mut self.translation.runtime,&mut self.translation.model] { if path.is_relative() {*path=base.join(&*path);} }
    }
}
pub fn default_path()->PathBuf { std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(||PathBuf::from(".")).join("Sonivra/config.toml") }

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn defaults_round_trip() {let c=Config::default(); let parsed:Config=toml::from_str(&toml::to_string(&c).unwrap()).unwrap(); parsed.validate().unwrap(); assert_eq!(parsed.translation.target_lang,"zh-hant");}
    #[test] fn vocabulary_lines() {let v=Vocabulary::parse("ホロライブ = hololive
宝鐘マリン
マリソ -> マリン # 常見誤認
# 註解
配信 => 直播");
        assert_eq!(v.glossary,vec![("ホロライブ".into(),"hololive".into()),("配信".into(),"直播".into())]);assert_eq!(v.terms,["ホロライブ","宝鐘マリン","マリン","配信"]);assert_eq!(v.fix("マリソ船長"),"マリン船長");}
    #[test] fn vocabulary_edge_cases() {
        let v=Vocabulary::parse("C# = シーシャープ
配信 =
マリソ -> マリン
マリン -> マリーン
ホロ -> ホロライブ");
        assert_eq!(v.glossary,vec![("C#".into(),"シーシャープ".into())]);assert!(!v.terms.iter().any(|t|t.contains('=')));
        assert_eq!(v.fix("マリソ船長"),"マリン船長","a replacement is not rewritten by a later rule");
        assert_eq!(v.fix("ホロライブ"),"ホロライブ","text that already reads right is kept");
    }
    #[test] fn reject_invalid_range() {let mut c=Config::default();c.audio.max_segment_ms=0;assert!(c.validate().is_err());c=Config::default();c.preference=4;assert!(c.validate().is_err());c=Config::default();c.preference=2;assert!(c.validate().is_ok());}
    #[test] fn preserve_partial_config() {let c:Config=toml::from_str("english = true\n[translation]\ntarget_lang = 'en'").unwrap();assert!(c.english);assert_eq!(c.translation.target_lang,"en");assert_eq!(c.audio.silence_ms,450);assert_eq!(c.preference,0);}
    #[test] fn load_repairs_values_the_app_cannot_run() {
        let dir=std::env::temp_dir().join(format!("sonivra-repair-{}",std::process::id()));
        let _=fs::create_dir_all(&dir);let path=dir.join("config.toml");
        fs::write(&path,"[subtitles]\nfont_size = 4\ntarget_color = 'red'\n[audio]\nthreshold = 9\n[translation]\nfamily = 'nope'\nmodel = 'models/Hy-MT3-7B-Q4_K_M.gguf'\n").unwrap();
        let loaded=Config::load(&path).unwrap();
        assert_eq!(loaded.subtitles.font_size,12);
        assert_eq!(loaded.subtitles.target_color,Config::default().subtitles.target_color);
        assert_eq!(loaded.audio.threshold,Config::default().audio.threshold);
        assert_eq!(loaded.translation.family,"hy-mt3");
        fs::write(&path,"[translation]\nfamily = 'chat'\nmodel = 'models/plamo-3-translate-8b-Q4_K_M.gguf'\nlocal = true\n").unwrap();
        assert_eq!(Config::load(&path).unwrap().translation.family,"chat");
        fs::write(&path,"[translation]\nfamily = 'hy-mt2'\nmodel = 'models/Hy-MT3-7B-Q4_K_M.gguf'\nlocal = true\n").unwrap();
        assert_eq!(Config::load(&path).unwrap().translation.family,"hy-mt3");
        fs::write(&path,"[transcript]\nobs_token = 'not-a-token'\nobs_port = 17890\n").unwrap();
        let loaded=Config::load(&path).unwrap();
        assert!(loaded.transcript.obs_token.is_empty());
        assert_eq!(loaded.transcript.obs_port,17890);
        let _=fs::remove_dir_all(dir);
    }
    #[test] fn unreadable_config_restores_the_previous_copy() {
        let dir=std::env::temp_dir().join(format!("sonivra-config-recover-{}",std::process::id()));
        let _=fs::create_dir_all(&dir);let path=dir.join("config.toml");
        let mut first=Config::default();first.preference=2;first.save(&path).unwrap();
        let mut second=first.clone();second.preference=1;second.save(&path).unwrap();
        assert_eq!(Config::load(&sidecar(&path,".bak")).unwrap().preference,2);
        fs::write(&path,"this is not toml [[[").unwrap();
        let (loaded,note)=Config::open(&path).unwrap();
        assert_eq!(loaded.preference,2);
        assert!(matches!(note,Some(Recovery::Restored(_))));
        assert!(sidecar(&path,".bad").is_file());
        let _=fs::remove_file(&path);
        let mut interrupted=second.clone();interrupted.preference=3;
        fs::write(sidecar(&path,".tmp"),toml::to_string_pretty(&interrupted).unwrap()).unwrap();
        let (loaded,note)=Config::open(&path).unwrap();
        assert_eq!(loaded.preference,3);
        assert!(note.is_none());
        assert!(path.is_file());
        let _=fs::remove_dir_all(dir);
    }
    #[test] fn stock_context_follows_the_target_language() {let dir=std::env::temp_dir().join(format!("sonivra-context-{}",std::process::id()));let _=fs::create_dir_all(&dir);let path=dir.join("config.toml");fs::write(&path,"[translation]\ntarget_lang = 'en'\ncontext = \"即時對話字幕。使用臺灣自然口語，保留原意、語氣、猶豫、重複與未完句，避免文言、翻譯腔、逐字硬譯與過度壓縮。\"\n").unwrap();let loaded=Config::load(&path).unwrap();assert_eq!(loaded.translation.context,stock_context("en"));fs::write(&path,"[translation]\ntarget_lang = 'ja'\ncontext = \"番組名を残す\"\n").unwrap();assert_eq!(Config::load(&path).unwrap().translation.context,"番組名を残す");let _=fs::remove_dir_all(dir);}
}
