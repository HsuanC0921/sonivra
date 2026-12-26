use crate::config::Audio;
use std::{collections::VecDeque, sync::{Arc, atomic::{AtomicBool,AtomicU64,Ordering}},time::{Instant,Duration}};

pub const SAMPLE_RATE:u32=16000;
#[derive(Clone)]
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
    /// An early copy was taken in this pause.
    peeked:bool,
    /// True after a frame quieter than the user threshold. Until then the adaptive floor stays off,
    /// so capture that starts during playback still hears the speech already playing.
    heard_quiet:bool,
    floor_blocks:[f32;6], floor_slot:usize, floor_now:f32, floor_peak:f32, floor_len:usize,
    /// Consecutive steady 250 ms blocks. Speech rarely stays even for a second; music and noise do.
    steady_run:usize,
    /// Last level accepted as background, so music under speech can raise the floor again as soon as it returns.
    background_level:f32 }
impl Segmenter {
    pub fn new(cfg:Audio)->Self {Self{cfg,pre:VecDeque::with_capacity(3200),audio:Vec::new(),quiet:0,voiced:0,onset:None,since_end:usize::MAX,peeked:false,heard_quiet:false,floor_blocks:[f32::INFINITY;6],floor_slot:0,floor_now:f32::INFINITY,floor_peak:0.,floor_len:0,steady_run:0,background_level:f32::INFINITY}}
    pub fn update(&mut self,cfg:&Audio){self.cfg.threshold=cfg.threshold;self.cfg.silence_ms=cfg.silence_ms;self.cfg.min_speech_ms=cfg.min_speech_ms;self.cfg.max_segment_ms=cfg.max_segment_ms;self.cfg.early=cfg.early;}
    pub fn feed(&mut self,chunk:&[f32],now:Instant)->Option<Segment> {
        if chunk.is_empty(){return None;}
        let rms=(chunk.iter().map(|v|v*v).sum::<f32>()/chunk.len() as f32).sqrt();
        if rms<self.cfg.threshold{self.heard_quiet=true;}
        // Steady music or noise raises the threshold above itself, so pauses in speech still end a segment.
        // Only a steady block may raise the floor: speech keeps dipping, so its quietest moment stays the background.
        self.floor_now=self.floor_now.min(rms);self.floor_peak=self.floor_peak.max(rms);self.floor_len+=chunk.len();
        if self.floor_len>=FLOOR_BLOCK{
            let steady=self.floor_peak<=self.floor_now*1.35+0.0004;
            self.steady_run=if steady{self.steady_run+1}else{0};
            // A short even stretch can be a held vowel. A quiet bed, a returning background, or 1 s of unchanged level may raise the floor.
            let returning=self.background_level.is_finite()&&self.floor_now<=self.background_level*1.5+0.0004;
            let background=steady&&(self.floor_now<=self.cfg.threshold*2.||returning||self.steady_run>=4);
            if background{self.background_level=self.floor_now;}
            self.floor_blocks[self.floor_slot]=if background{self.floor_now}else{f32::INFINITY};
            self.floor_slot=(self.floor_slot+1)%6;self.floor_now=f32::INFINITY;self.floor_peak=0.;self.floor_len=0;
        }
        // An unfinished block is infinite. Treating that as the floor would jump the threshold to the cap and cut speech.
        let floor=self.floor_blocks.iter().copied().chain(std::iter::once(self.floor_now)).filter(|v|v.is_finite()).fold(f32::INFINITY,f32::min);
        let adapted=if floor.is_finite(){self.cfg.threshold.max((floor*FLOOR_FACTOR).min(FLOOR_CAP))}else{self.cfg.threshold};
        let base=if self.heard_quiet{adapted}else{self.cfg.threshold};
        // Speech that resumes within 1.5 s of a segment end is a continuation, so it gets the lower in-speech threshold.
        let threshold=if self.onset.is_some()||self.since_end<24000{base*0.65}else{base};
        if self.onset.is_none(){self.since_end=self.since_end.saturating_add(chunk.len());}
        if rms>=threshold {
            if self.onset.is_none(){
                self.onset=Some(now-Duration::from_secs_f32((self.pre.len()+chunk.len()) as f32/SAMPLE_RATE as f32));
                self.audio.extend(self.pre.drain(..));
            }
            self.quiet=0;self.voiced+=chunk.len();self.peeked=false;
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
        let tail=self.audio.split_off(best);self.peeked=false;let tail_time=Duration::from_secs_f64(tail.len() as f64/16000.);
        self.quiet=0;
        let segment=self.flush(now-tail_time).map(|mut s|{s.submitted=now;s});
        // Only the loud part of the remainder counts as speech, so a silent remainder is not recognized later.
        let floor=self.cfg.threshold*0.65;
        self.voiced=tail.chunks(320).filter(|c|(c.iter().map(|v|v*v).sum::<f32>()/c.len() as f32).sqrt()>=floor).map(|c|c.len()).sum();
        self.onset=Some(now-tail_time);self.audio=tail;
        segment
    }
    /// Once per pause that has not yet ended the segment, the audio so far, to recognize ahead of the end.
    /// The later [`Self::flush`] still returns the finished segment, so a failed early recognition cannot drop the sentence.
    pub fn peek(&mut self,now:Instant)->Option<Segment>{
        let needed=self.needed_silence();
        let early=EARLY.min(needed.saturating_sub(320)).max(320.min(needed.saturating_sub(1)));
        if !self.cfg.early||self.peeked||self.onset.is_none()||self.quiet<early||self.quiet>=needed||self.voiced<self.cfg.min_speech_ms as usize*16{return None;}
        self.peeked=true;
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
        self.peeked=false;
        if voiced<self.cfg.min_speech_ms as usize*16{return None;}
        Some(Segment{id:0,audio,onset,ended,submitted:now})
    }
}
#[derive(Clone)]
pub struct Cancellation {pub stop:Arc<AtomicBool>,pub latest:Arc<AtomicU64>,pub id:u64,/// Finished sentences keep translating after the next one starts. Provisional work still stops.
    pub hold:bool}
impl Cancellation {
    pub fn cancelled(&self)->bool {self.stop.load(Ordering::Relaxed)||(!self.hold&&self.latest.load(Ordering::Acquire)!=self.id)}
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
    /// Latest raw partial, kept so a rewritten guess is shown only after the next pass agrees.
    interim_raw:String,
    /// Corrected translations of earlier sentences (segment id, original, new translation), taken by the UI.
    pub revisions:Vec<(u64,String,String)>,pub revised:u64,
    /// Finished source text by segment id, so a translation that lands after the next sentence can still be kept.
    finished:VecDeque<(u64,String)>,
    /// Translations the UI should attach to the matching line (id, source, translation).
    pub translations:Vec<(u64,String,String)>,
    /// Semantic error category (localized in the UI) and the raw backend detail.
    pub error_key:String,pub error:String,
    pub voice:bool,pub asr_busy:bool,pub translating:bool,
    /// File names of models currently resident in workers.
    pub loaded:Vec<String>,pub download_file:String,
    /// Set by a finished download (artifact file name, or "runtimes"); consumed by the UI.
    pub download_done:Option<String>,
    pub running:bool,pub loading:bool,pub latest_id:u64,pub rms:f32,
    /// Stop was requested and the last sentence is still being recognized or translated.
    pub finishing:bool,
    pub asr_ms:f64,pub first_token_ms:f64,pub full_ms:f64,pub endpoint_ms:f64,
    /// Speech end to finished translation, per segment (newest 500).
    pub latencies:VecDeque<f64>,
    pub after_speech_ms:f64,pub queue_ms:f64,
    pub asr_pid:u32,pub translation_pid:u32,pub backlog:usize,pub translation_backlog:usize,pub dropped:u64,
    pub audio_frames:u64,pub actual_asr:String,pub model_info:String,
    pub downloaded:u64,pub download_total:u64,pub download_busy:bool,
    pub changed:Option<Instant>,
    /// WAV-file recognition, not a live capture session.
    pub file_test:bool,pub file_done:bool,pub record_failed:bool,
}
impl Snapshot {
    pub fn fail(&mut self,key:&str,detail:String){self.error_key=key.into();self.error=detail;}
    pub fn clear_error(&mut self){self.error_key.clear();self.error.clear();}
    pub fn source(&mut self,id:u64,text:String){if id>=self.interim_id{self.interim.clear();self.interim_target.clear();self.interim_raw.clear();}if id>=self.latest_id{let same=id==self.latest_id&&self.source==text;self.latest_id=id;self.source=text.clone();if !same{self.target.clear();self.changed=Some(Instant::now());}}if let Some(slot)=self.finished.iter_mut().rev().find(|slot|slot.0==id){slot.1=text;}else{self.finished.push_back((id,text));while self.finished.len()>32{self.finished.pop_front();}}}
    pub fn partial(&mut self,id:u64,text:String){
        if id<=self.latest_id{return;}
        if id!=self.interim_id{self.interim_raw.clear();self.interim.clear();self.interim_target.clear();}
        self.interim_id=id;
        // A guess that only grows can appear at once. A rewrite waits until the next pass repeats it.
        let shown=if self.interim_raw.is_empty()||text.starts_with(&self.interim_raw)||self.interim_raw.starts_with(&text){text.clone()}else{shared_prefix(&self.interim_raw,&text)};
        self.interim_raw=text;
        if shown!=self.interim{self.interim=shown;self.interim_target.clear();}
    }
    pub fn translation(&mut self,id:u64,text:String)->bool {if id!=self.latest_id{return false;}self.target=text;self.changed=Some(Instant::now());true}
    fn source_matches(&self,id:u64,source:&str)->bool{self.finished.iter().rev().any(|slot|slot.0==id&&slot.1==source)}
    /// Shows a streaming translation only while that sentence is still the live line.
    pub fn accept_translation(&mut self,id:u64,source:&str,text:String)->bool{
        if id!=self.latest_id||!self.source_matches(id,source){return false;}
        self.target=text;self.changed=Some(Instant::now());true
    }
    /// Records the finished translation so the log can keep it after the next sentence has started.
    pub fn remember_translation(&mut self,id:u64,source:&str,text:String){
        if !self.source_matches(id,source){return;}
        if id==self.latest_id{self.target=text.clone();self.changed=Some(Instant::now());}
        self.translations.push((id,source.into(),text));
    }
}
fn shared_prefix(left:&str,right:&str)->String{left.chars().zip(right.chars()).take_while(|(a,b)|a==b).map(|(c,_)|c).collect()}
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn soft_speech_and_hangover(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);for _ in 0..10{assert!(s.feed(&vec![0.004;320],t).is_none());}let mut out=None;for _ in 0..24{if let Some(x)=s.feed(&vec![0.0;320],t){out=Some(x)}}assert!(out.unwrap().audio.len()<=16000);}
    #[test] fn bounded_segments(){let mut cfg=Audio::default();cfg.max_segment_ms=1000;let mut s=Segmenter::new(cfg);let t=Instant::now();warm(&mut s,t);let mut longest=0;for _ in 0..300{if let Some(x)=s.feed(&vec![0.01;320],t){longest=longest.max(x.audio.len())}}assert!(longest<=16000);assert!(longest>0);}
    #[test] fn long_speech_ends_on_short_pause(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);for i in 0..300{let l=if i%6==0{0.001}else{0.01};assert!(s.feed(&vec![l;320],t).is_none());}let mut cut=None;for i in 0..20{if s.feed(&vec![0.0;320],t).is_some(){cut=Some(i);break;}}assert!(cut.unwrap()<15,"6 s of speech should end on a pause shorter than 300 ms");}
    #[test] fn short_phrase_keeps_full_pause(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);for _ in 0..25{s.feed(&vec![0.01;320],t);}for _ in 0..21{assert!(s.feed(&vec![0.0;320],t).is_none());}}
    #[test] fn length_limit_cuts_at_quietest_point(){let mut cfg=Audio::default();cfg.max_segment_ms=2000;let mut s=Segmenter::new(cfg);let t=Instant::now();warm(&mut s,t);let mut out=None;for i in 0..100{let level=if i==80{0.0}else if i%6==3{0.001}else{0.01};if let Some(x)=s.feed(&vec![level;320],t){out=Some(x);break;}}assert_eq!(out.unwrap().audio.len(),2560+80*320+160,"160 ms of lead-in, then audio up to the quietest point");assert!(s.active());}
    #[test] fn quiet_continuation_after_segment(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);for _ in 0..50{s.feed(&vec![0.01;320],t);}let mut ended=false;for _ in 0..30{ended|=s.feed(&vec![0.0;320],t).is_some();}assert!(ended);s.feed(&vec![0.0025;320],t);assert!(s.active(),"0.0025 is below the onset threshold but continues speech");let mut fresh=Segmenter::new(Audio::default());fresh.feed(&vec![0.0025;320],t);assert!(!fresh.active());}
    #[test] fn interim_replaced_by_final(){let mut s=Snapshot::default();s.source(1,"一".into());s.partial(2,"に".into());assert_eq!(s.interim,"に");s.partial(1,"舊".into());assert_eq!(s.interim,"に");s.source(2,"二".into());assert!(s.interim.is_empty());}
    #[test] fn rewritten_interim_waits_for_the_next_pass(){
        let mut s=Snapshot::default();
        s.partial(1,"今日は".into());assert_eq!(s.interim,"今日は");
        s.partial(1,"今日は寒い".into());assert_eq!(s.interim,"今日は寒い","a longer guess that keeps the earlier words can show at once");
        s.partial(1,"きょうはさむい".into());assert_eq!(s.interim,"","a rewrite is held until the next pass agrees");
        s.partial(1,"きょうはさむい".into());assert_eq!(s.interim,"きょうはさむい");
        s.partial(1,"今日は寒い".into());assert!(s.interim.is_empty());
        s.partial(1,"今日は寒いです".into());assert_eq!(s.interim,"今日は寒いです","once the rewrite is the latest guess, a longer follow-up can show");
        s.partial(1,"きょうはあつい".into());assert!(s.interim.is_empty());
        s.partial(1,"今日は暑い".into());assert!(s.interim.is_empty(),"a second rewrite still waits");
        s.partial(1,"今日は暑い".into());assert_eq!(s.interim,"今日は暑い");
        s.partial(1,"今日は暑いね".into());assert_eq!(s.interim,"今日は暑いね");
        s.partial(1,"今日は寒いよ".into());assert_eq!(s.interim,"今日は","only the words both passes share are shown");
    }
    #[test] fn early_copy_stands_unless_speech_resumes(){
        let t=Instant::now();let mut s=Segmenter::new(Audio::default());warm(&mut s,t);
        for _ in 0..25{s.feed(&vec![0.01;320],t);}
        let mut peeks=0;let mut finals=0;
        for _ in 0..30{if s.feed(&vec![0.;320],t).is_some(){finals+=1;}if s.peek(t).is_some(){peeks+=1;}}
        assert_eq!(peeks,1,"a short pause produces one early copy");assert_eq!(finals,1,"the finished segment is still delivered if the early copy fails");assert!(!s.active());
        for _ in 0..25{s.feed(&vec![0.01;320],t);}for _ in 0..12{s.feed(&vec![0.;320],t);}
        let early=s.peek(t).unwrap().audio;for _ in 0..10{s.feed(&vec![0.01;320],t);}
        let mut last=None;for _ in 0..30{if let Some(x)=s.feed(&vec![0.;320],t){last=Some(x);}if let Some(x)=s.peek(t){last=Some(x);}}
        assert!(last.unwrap().audio.len()>early.len(),"speech after the copy sends the whole segment again");assert!(!s.active());
    }
    #[test] fn starts_during_steady_speech(){
        let t=Instant::now();let mut s=Segmenter::new(Audio::default());
        for _ in 0..80{s.feed(&vec![0.01;320],t);}
        assert!(s.active(),"capture that starts during playback must still hear the speech");
    }
    #[test] fn early_copy_when_pause_is_short(){
        let mut cfg=Audio::default();cfg.silence_ms=200;let mut s=Segmenter::new(cfg);let t=Instant::now();warm(&mut s,t);
        for _ in 0..25{s.feed(&vec![0.01;320],t);}
        let mut peeked=false;for _ in 0..12{s.feed(&vec![0.;320],t);peeked|=s.peek(t).is_some();}
        assert!(peeked,"a 200 ms end pause still leaves room for an early copy");
    }
    /// Speech in a real stream starts after some background, which is what the threshold adapts to.
    fn warm(s:&mut Segmenter,t:Instant){for _ in 0..13{s.feed(&vec![0.0003;320],t);}}
    #[test] fn even_speech_is_not_cut_as_background(){
        let t=Instant::now();let mut s=Segmenter::new(Audio::default());warm(&mut s,t);
        // Under a second of nearly even speech, louder than the threshold but steady inside each 250 ms.
        for i in 0..40{let l=if i%8==0{0.009}else{0.01};assert!(s.feed(&vec![l;320],t).is_none(),"even speech must stay one segment");}
        assert!(s.active());
        let mut ended=false;for _ in 0..30{ended|=s.feed(&vec![0.0;320],t).is_some();}
        assert!(ended,"the pause after even speech still ends the segment");
    }
    #[test] fn steady_music_does_not_hold_a_segment_open(){
        let t=Instant::now();let mut s=Segmenter::new(Audio::default());warm(&mut s,t);
        // Music at 0.02 under speech bursts at 0.08: each burst is a segment that ends in the music.
        for _ in 0..200{s.feed(&vec![0.02;320],t);}assert!(!s.active(),"music alone is not speech");
        let mut ended=0;for _ in 0..3{for _ in 0..40{s.feed(&vec![0.08;320],t);}for _ in 0..60{if s.feed(&vec![0.02;320],t).is_some(){ended+=1;}}}
        assert!(ended>=2,"pauses over music end segments, got {ended}");
    }
    #[test] fn reject_click(){let mut s=Segmenter::new(Audio::default());let t=Instant::now();warm(&mut s,t);s.feed(&vec![0.05;320],t);for _ in 0..30{assert!(s.feed(&vec![0.;320],t).is_none());}}
    #[test] fn stale_translation_cannot_overwrite(){let mut s=Snapshot::default();s.source(1,"一".into());s.source(2,"二".into());assert!(!s.translation(1,"舊".into()));assert!(s.translation(2,"新".into()));assert_eq!(s.target,"新");}
    #[test] fn translation_cancelled_on_switch(){let c=Cancellation{stop:Arc::new(AtomicBool::new(false)),latest:Arc::new(AtomicU64::new(1)),id:1,hold:false};assert!(!c.cancelled());c.latest.store(2,Ordering::Release);assert!(c.cancelled());}
    #[test] fn finished_translation_keeps_going_after_the_next_sentence(){let c=Cancellation{stop:Arc::new(AtomicBool::new(false)),latest:Arc::new(AtomicU64::new(1)),id:1,hold:true};c.latest.store(2,Ordering::Release);assert!(!c.cancelled());c.stop.store(true,Ordering::Release);assert!(c.cancelled());}
    #[test] fn late_translation_is_kept_without_replacing_the_live_line(){let mut s=Snapshot::default();s.source(1,"一".into());s.source(2,"二".into());assert!(!s.accept_translation(1,"一","舊譯".into()));assert_eq!(s.target,"");s.remember_translation(1,"一","舊譯".into());assert_eq!(s.target,"");assert_eq!(s.translations,[(1,"一".into(),"舊譯".into())]);s.remember_translation(1,"改過","不該留下".into());assert_eq!(s.translations.len(),1);assert!(s.accept_translation(2,"二","新譯".into()));assert_eq!(s.target,"新譯");}
    #[test] fn repeated_utterances_are_not_deleted(){let mut s=Snapshot::default();s.source(1,"はい".into());s.source(2,"はい".into());assert_eq!(s.latest_id,2);assert_eq!(s.source,"はい");}
    #[test] fn an_unchanged_sentence_keeps_its_translation(){let mut s=Snapshot::default();s.source(1,"はい".into());assert!(s.translation(1,"好".into()));s.source(1,"はい".into());assert_eq!(s.target,"好");s.source(1,"はい、そうです".into());assert_eq!(s.target,"");}
}
