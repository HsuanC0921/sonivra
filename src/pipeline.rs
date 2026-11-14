use crate::config::Audio;
use std::{collections::VecDeque, sync::{Arc, atomic::{AtomicBool,AtomicU64,Ordering}},time::{Instant,Duration}};

pub const SAMPLE_RATE:u32=16000;
pub struct Segment {pub id:u64,pub audio:Vec<f32>,pub onset:Instant,pub ended:Instant,pub submitted:Instant}
/// Pause after which a segment is recognized early (see [`Segmenter::peek`]).
const EARLY:usize=200*16;
/// How far above the steady background level a sound must rise to count as speech.
const FLOOR_FACTOR:f32=3.;
/// Upper limit of that raised threshold, so loud continuous speech cannot lift it past itself.
const FLOOR_CAP:f32=0.15;
/// The background level is the quietest 20 ms of the last 1.5 s, kept as six minima of 250 ms each.
const FLOOR_BLOCK:usize=4000;
pub struct Segmenter { cfg:Audio, pre:VecDeque<f32>, audio:Vec<f32>, quiet:usize, voiced:usize, onset:Option<Instant>, since_end:usize,
    /// An early copy was taken in this pause, and whether no speech came after it.
    peeked:bool, delivered:bool,
    floor_blocks:[f32;6], floor_slot:usize, floor_now:f32, floor_len:usize }
impl Segmenter {
    pub fn new(cfg:Audio)->Self {Self{cfg,pre:VecDeque::with_capacity(3200),audio:Vec::new(),quiet:0,voiced:0,onset:None,since_end:usize::MAX,peeked:false,delivered:false,floor_blocks:[f32::MAX;6],floor_slot:0,floor_now:f32::MAX,floor_len:0}}
    pub fn update(&mut self,cfg:&Audio){self.cfg.threshold=cfg.threshold;self.cfg.silence_ms=cfg.silence_ms;self.cfg.min_speech_ms=cfg.min_speech_ms;self.cfg.max_segment_ms=cfg.max_segment_ms;self.cfg.early=cfg.early;}
    pub fn feed(&mut self,chunk:&[f32],now:Instant)->Option<Segment> {
        if chunk.is_empty(){return None;}
        let rms=(chunk.iter().map(|v|v*v).sum::<f32>()/chunk.len() as f32).sqrt();
        // Steady music or noise raises the threshold above itself, so pauses in speech still end a segment.
        self.floor_now=self.floor_now.min(rms);self.floor_len+=chunk.len();
        if self.floor_len>=FLOOR_BLOCK{self.floor_blocks[self.floor_slot]=self.floor_now;self.floor_slot=(self.floor_slot+1)%6;self.floor_now=f32::MAX;self.floor_len=0;}
        let floor=self.floor_blocks.iter().fold(self.floor_now,|a,b|a.min(*b));
        let base=self.cfg.threshold.max((floor*FLOOR_FACTOR).min(FLOOR_CAP));
        // Speech that resumes within 1.5 s of a segment end is a continuation, so it gets the lower in-speech threshold.
        let threshold=if self.onset.is_some()||self.since_end<24000{base*0.65}else{base};
        if self.onset.is_none(){self.since_end=self.since_end.saturating_add(chunk.len());}
        if rms>=threshold {
            if self.onset.is_none(){
                self.onset=Some(now-Duration::from_secs_f32((self.pre.len()+chunk.len()) as f32/SAMPLE_RATE as f32));
                self.audio.extend(self.pre.drain(..));
            }
            self.quiet=0;self.voiced+=chunk.len();self.peeked=false;self.delivered=false;
        } else if self.onset.is_some(){self.quiet+=chunk.len();}
        if self.onset.is_some(){self.audio.extend_from_slice(chunk);}
        else {self.pre.extend(chunk.iter().copied());while self.pre.len()>2560{self.pre.pop_front();}}
        let maximum=self.cfg.max_segment_ms as usize*16;
        if self.onset.is_none(){return None;}
        if self.audio.len()>=maximum{return self.cut(now);}
        if self.quiet>=self.needed_silence(){return self.flush(now);}
        None
    }
    /// Continuous speech rarely leaves the full pause, so the pause that ends a segment shrinks
    /// from `silence_ms` after 1.5 s to 150 ms at the length limit. Short phrases keep the full pause.
    fn needed_silence(&self)->usize{
        let base=self.cfg.silence_ms as usize*16;let floor=base.min(150*16);
        let (start,end)=(24000,self.cfg.max_segment_ms as usize*16);
        if end<=start||self.audio.len()<=start{return base;}
        base-(base-floor)*(self.audio.len()-start).min(end-start)/(end-start)
    }
    /// At the length limit, split at the quietest 20 ms of the last 1.5 s instead of mid-word,
    /// and keep the remainder as the start of the next segment.
    fn cut(&mut self,now:Instant)->Option<Segment>{
        let n=self.audio.len();let from=n.saturating_sub(24000).max(n/2);
        let (mut best,mut low)=(n,f32::MAX);
        for i in (from..n.saturating_sub(320)).step_by(320){let e:f32=self.audio[i..i+320].iter().map(|v|v*v).sum();if e<low{low=e;best=i+160;}}
        let tail=self.audio.split_off(best);self.delivered=false;let tail_time=Duration::from_secs_f64(tail.len() as f64/16000.);
        self.quiet=0;
        let segment=self.flush(now-tail_time).map(|mut s|{s.submitted=now;s});
        // Only the loud part of the remainder counts as speech, so a silent remainder is not recognized later.
        let floor=self.cfg.threshold*0.65;
        self.voiced=tail.chunks(320).filter(|c|(c.iter().map(|v|v*v).sum::<f32>()/c.len() as f32).sqrt()>=floor).map(|c|c.len()).sum();
        self.onset=Some(now-tail_time);self.audio=tail;
        segment
    }
    /// Once per pause of 200 ms that has not yet ended the segment, the audio so far, to recognize ahead of the end.
    /// If the pause then ends the segment with no more speech, [`Self::flush`] returns nothing because this copy was it.
    pub fn peek(&mut self,now:Instant)->Option<Segment>{
        if !self.cfg.early||self.peeked||self.onset.is_none()||self.quiet<EARLY||self.quiet>=self.needed_silence()||self.voiced<self.cfg.min_speech_ms as usize*16{return None;}
        self.peeked=true;self.delivered=true;
        Some(Segment{id:0,audio:self.audio.clone(),onset:self.onset?,ended:now-Duration::from_secs_f64(self.quiet as f64/16000.),submitted:now})
    }
    pub fn active(&self)->bool{self.onset.is_some()}
    /// Audio of the segment still in progress, for provisional recognition.
    pub fn pending(&self)->&[f32]{&self.audio}
    pub fn flush(&mut self,now:Instant)->Option<Segment>{
        let onset=self.onset.take()?;self.since_end=0;
        let voiced=std::mem::take(&mut self.voiced);
        let ended=now-Duration::from_secs_f64(self.quiet as f64/16000.);self.quiet=0;
        let audio=std::mem::take(&mut self.audio);
        let delivered=std::mem::take(&mut self.delivered);self.peeked=false;
        if delivered||voiced<self.cfg.min_speech_ms as usize*16{return None;}
        Some(Segment{id:0,audio,onset,ended,submitted:now})
    }
}
#[derive(Clone)]
pub struct Cancellation {pub stop:Arc<AtomicBool>,pub latest:Arc<AtomicU64>,pub id:u64}
impl Cancellation {
    pub fn cancelled(&self)->bool {self.stop.load(Ordering::Relaxed)||self.latest.load(Ordering::Acquire)!=self.id}
    pub async fn wait(&self){while !self.cancelled(){tokio::time::sleep(Duration::from_millis(25)).await;}}
}
/// Engine lifecycle state. The UI maps each phase to localized text.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum Phase{#[default]Idle,LoadingAsr,LoadingTranslation,Listening,Reconnecting,Stopped,Failed,Testing,TestDone,TestFailed}
#[derive(Default,Clone,Debug)]
pub struct Snapshot {
    pub phase:Phase,pub device:String,pub source:String,pub target:String,
    /// Provisional text of the segment still being spoken; replaced by the final result.
    pub interim:String,pub interim_id:u64,pub interim_target:String,
    /// Corrected translations of earlier sentences (original, new translation), taken by the UI.
    pub revisions:Vec<(String,String)>,pub revised:u64,
    /// Semantic error category (localized in the UI) and the raw backend detail.
    pub error_key:String,pub error:String,
    pub voice:bool,pub asr_busy:bool,pub translating:bool,
    /// File names of models currently resident in workers.
    pub loaded:Vec<String>,pub download_file:String,
    /// Set by a finished download (artifact file name, or "runtimes"); consumed by the UI.
    pub download_done:Option<String>,
    pub running:bool,pub loading:bool,pub latest_id:u64,pub rms:f32,
    pub asr_ms:f64,pub first_token_ms:f64,pub full_ms:f64,pub endpoint_ms:f64,
    /// Speech end to finished translation, per segment (newest 500).
    pub latencies:VecDeque<f64>,
    pub after_speech_ms:f64,pub queue_ms:f64,
    pub asr_pid:u32,pub translation_pid:u32,pub backlog:usize,pub dropped:u64,
    pub audio_frames:u64,pub actual_asr:String,pub model_info:String,
    pub downloaded:u64,pub download_total:u64,pub download_busy:bool,
    pub changed:Option<Instant>,
}
impl Snapshot {
    pub fn fail(&mut self,key:&str,detail:String){self.error_key=key.into();self.error=detail;}
    pub fn clear_error(&mut self){self.error_key.clear();self.error.clear();}
    pub fn source(&mut self,id:u64,text:String){if id>=self.interim_id{self.interim.clear();self.interim_target.clear();}if id>=self.latest_id{self.latest_id=id;self.source=text;self.target.clear();self.changed=Some(Instant::now());}}
    pub fn partial(&mut self,id:u64,text:String){if id>self.latest_id{self.interim_id=id;self.interim=text;}}
    pub fn translation(&mut self,id:u64,text:String)->bool {if id!=self.latest_id{return false;}self.target=text;self.changed=Some(Instant::now());true}
}
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn soft_speech_and_hangover(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);for _ in 0..10{assert!(s.feed(&vec![0.004;320],t).is_none());}let mut out=None;for _ in 0..24{if let Some(x)=s.feed(&vec![0.0;320],t){out=Some(x)}}assert!(out.unwrap().audio.len()<=16000);}
    #[test] fn bounded_segments(){let mut cfg=Audio::default();cfg.max_segment_ms=1000;let mut s=Segmenter::new(cfg);let t=Instant::now();warm(&mut s,t);let mut longest=0;for _ in 0..300{if let Some(x)=s.feed(&vec![0.01;320],t){longest=longest.max(x.audio.len())}}assert!(longest<=16000);assert!(longest>0);}
    #[test] fn long_speech_ends_on_short_pause(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);for i in 0..300{let l=if i%6==0{0.001}else{0.01};assert!(s.feed(&vec![l;320],t).is_none());}let mut cut=None;for i in 0..20{if s.feed(&vec![0.0;320],t).is_some(){cut=Some(i);break;}}assert!(cut.unwrap()<15,"6 s of speech should end on a pause shorter than 300 ms");}
    #[test] fn short_phrase_keeps_full_pause(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);for _ in 0..25{s.feed(&vec![0.01;320],t);}for _ in 0..21{assert!(s.feed(&vec![0.0;320],t).is_none());}}
    #[test] fn length_limit_cuts_at_quietest_point(){let mut cfg=Audio::default();cfg.max_segment_ms=2000;let mut s=Segmenter::new(cfg);let t=Instant::now();warm(&mut s,t);let mut out=None;for i in 0..100{let level=if i==80{0.0}else if i%6==3{0.001}else{0.01};if let Some(x)=s.feed(&vec![level;320],t){out=Some(x);break;}}assert_eq!(out.unwrap().audio.len(),2560+80*320+160,"160 ms of lead-in, then audio up to the quietest point");assert!(s.active());}
    #[test] fn quiet_continuation_after_segment(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);for _ in 0..50{s.feed(&vec![0.01;320],t);}let mut ended=false;for _ in 0..30{ended|=s.feed(&vec![0.0;320],t).is_some();}assert!(ended);s.feed(&vec![0.0025;320],t);assert!(s.active(),"0.0025 is below the onset threshold but continues speech");let mut fresh=Segmenter::new(Audio::default());fresh.feed(&vec![0.0025;320],t);assert!(!fresh.active());}
    #[test] fn interim_replaced_by_final(){let mut s=Snapshot::default();s.source(1,"一".into());s.partial(2,"に".into());assert_eq!(s.interim,"に");s.partial(1,"舊".into());assert_eq!(s.interim,"に");s.source(2,"二".into());assert!(s.interim.is_empty());}
    #[test] fn early_copy_stands_unless_speech_resumes(){
        let t=Instant::now();let mut s=Segmenter::new(Audio::default());warm(&mut s,t);
        for _ in 0..25{s.feed(&vec![0.01;320],t);}
        let mut peeks=0;let mut finals=0;
        for _ in 0..30{if s.feed(&vec![0.;320],t).is_some(){finals+=1;}if s.peek(t).is_some(){peeks+=1;}}
        assert_eq!((peeks,finals),(1,0),"the early copy is the segment");assert!(!s.active());
        for _ in 0..25{s.feed(&vec![0.01;320],t);}for _ in 0..12{s.feed(&vec![0.;320],t);}
        let early=s.peek(t).unwrap().audio;for _ in 0..10{s.feed(&vec![0.01;320],t);}
        let mut last=None;for _ in 0..30{if let Some(x)=s.feed(&vec![0.;320],t){last=Some(x);}if let Some(x)=s.peek(t){last=Some(x);}}
        assert!(last.unwrap().audio.len()>early.len(),"speech after the copy sends the whole segment again");assert!(!s.active());
    }
    /// Speech in a real stream starts after some background, which is what the threshold adapts to.
    fn warm(s:&mut Segmenter,t:Instant){for _ in 0..13{s.feed(&vec![0.0003;320],t);}}
    #[test] fn steady_music_does_not_hold_a_segment_open(){
        let t=Instant::now();let mut s=Segmenter::new(Audio::default());warm(&mut s,t);
        // Music at 0.02 under speech bursts at 0.08: each burst is a segment that ends in the music.
        for _ in 0..200{s.feed(&vec![0.02;320],t);}assert!(!s.active(),"music alone is not speech");
        let mut ended=0;for _ in 0..3{for _ in 0..40{s.feed(&vec![0.08;320],t);}for _ in 0..60{if s.feed(&vec![0.02;320],t).is_some(){ended+=1;}}}
        assert!(ended>=2,"pauses over music end segments, got {ended}");
    }
    #[test] fn reject_click(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);s.feed(&vec![0.05;320],t);for _ in 0..30{assert!(s.feed(&vec![0.;320],t).is_none());}}
    #[test] fn stale_translation_cannot_overwrite(){let mut s=Snapshot::default();s.source(1,"一".into());s.source(2,"二".into());assert!(!s.translation(1,"舊".into()));assert!(s.translation(2,"新".into()));assert_eq!(s.target,"新");}
    #[test] fn translation_cancelled_on_switch(){let c=Cancellation{stop:Arc::new(AtomicBool::new(false)),latest:Arc::new(AtomicU64::new(1)),id:1};assert!(!c.cancelled());c.latest.store(2,Ordering::Release);assert!(c.cancelled());}
    #[test] fn repeated_utterances_are_not_deleted(){let mut s=Snapshot::default();s.source(1,"はい".into());s.source(2,"はい".into());assert_eq!(s.latest_id,2);assert_eq!(s.source,"はい");}
}
