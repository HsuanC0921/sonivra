use anyhow::Result;
use crossbeam_channel::{Sender,bounded};
use std::{collections::VecDeque,path::PathBuf,sync::{Arc,Mutex,atomic::{AtomicBool,AtomicU64,Ordering}},thread::{self,JoinHandle},time::{Duration,Instant}};
use crate::{config::Config,pipeline::{Snapshot,Segment,Segmenter,Cancellation,Phase},worker::Worker,translation::Translator,audio};
pub type Shared=Arc<Mutex<Snapshot>>;
#[derive(Clone,Debug,Default,PartialEq)]
pub struct LiveWords{pub glossary:String,pub context:String,pub prompt:String,pub enabled:bool,pub refine:bool,pub interim:bool,pub language:String,pub source_lang:String,pub target_lang:String,pub temperature:f32,pub max_tokens:u32,pub debounce_ms:u32,pub history_turns:usize}
impl LiveWords{
    /// Request-time settings. Automatic recognition also leaves the translation source language automatic.
    pub fn from_config(cfg:&Config)->Self{
        Self{glossary:cfg.translation.glossary.clone(),context:cfg.translation.context.clone(),prompt:cfg.asr.prompt.clone(),enabled:cfg.translation.enabled,refine:cfg.translation.refine,interim:cfg.translation.interim,language:cfg.asr.language.clone(),source_lang:if cfg.asr.language=="auto"{"auto".into()}else{cfg.translation.source_lang.clone()},target_lang:cfg.translation.target_lang.clone(),temperature:cfg.translation.temperature,max_tokens:cfg.translation.max_tokens,debounce_ms:cfg.translation.debounce_ms,history_turns:cfg.translation.history_turns}
    }
}
pub enum Control{Start(Config),File(Config,PathBuf),Translate(Config,String),Vad(crate::config::Audio),Words(LiveWords),Retry,Stop,Quit}
pub struct Engine {pub snapshot:Shared,pub control:Sender<Control>,pub stop:Arc<AtomicBool>,
    /// Pause keeps both workers resident and only discards captured audio.
    pub paused:Arc<AtomicBool>,
    /// Provisional text can be turned on or off while a session is running.
    pub interim:Arc<AtomicBool>,
    /// Stop a running session after the last sentence is recognized and translated. Loading still cancels at once.
    finish:Arc<AtomicBool>,coordinator:Mutex<Option<JoinHandle<()>>>,live:Arc<LiveLink>,
    /// Ask the workers to try the sentence that just failed.
    retry:Arc<AtomicU64>}
/// Latest audio and word settings. They are kept even while models are still loading, so an edit made then is not lost.
struct LiveState{audio:Option<Arc<Mutex<crate::config::Audio>>>,words:Option<Arc<Mutex<LiveWords>>>,pending_audio:Option<crate::config::Audio>,pending_words:Option<LiveWords>}
struct LiveLink(Mutex<LiveState>);
impl LiveLink{
    fn new()->Self{Self(Mutex::new(LiveState{audio:None,words:None,pending_audio:None,pending_words:None}))}
    fn clear(&self){*self.0.lock().unwrap()=LiveState{audio:None,words:None,pending_audio:None,pending_words:None};}
    fn apply_audio(&self,audio:crate::config::Audio){let mut live=self.0.lock().unwrap();if let Some(slot)=&live.audio{*slot.lock().unwrap()=audio.clone();}live.pending_audio=Some(audio);}
    fn apply_words(&self,words:LiveWords){let mut live=self.0.lock().unwrap();if let Some(slot)=&live.words{*slot.lock().unwrap()=words.clone();}live.pending_words=Some(words);}
    fn attach(&self,session:&Session){
        let mut live=self.0.lock().unwrap();
        live.audio=Some(session.audio_settings.clone());
        live.words=Some(session.words.clone());
        if let Some(audio)=live.pending_audio.clone(){*session.audio_settings.lock().unwrap()=audio;}
        if let Some(words)=live.pending_words.clone(){*session.words.lock().unwrap()=words;}
    }
}
struct Session{stop:Arc<AtomicBool>,finish:Arc<AtomicBool>,audio_settings:Arc<Mutex<crate::config::Audio>>,words:Arc<Mutex<LiveWords>>,threads:Vec<JoinHandle<()>>,capture_done:Arc<AtomicBool>,asr_done:Arc<AtomicBool>,translation_done:Arc<AtomicBool>,drain_for:Duration}
impl Drop for Session{
    fn drop(&mut self){
        // A user stop or quit lets the last sentence finish. Starting again still cancels at once.
        if !self.stop.load(Ordering::Relaxed){
            self.finish.store(true,Ordering::Release);
            let deadline=Instant::now()+self.drain_for;
            while Instant::now()<deadline&&!(self.capture_done.load(Ordering::Acquire)&&self.asr_done.load(Ordering::Acquire)&&self.translation_done.load(Ordering::Acquire)){thread::sleep(Duration::from_millis(20));}
        }
        self.stop.store(true,Ordering::Release);
        for thread in self.threads.drain(..){let _=thread.join();}
    }
}
fn file_name(path:&std::path::Path)->String{path.file_name().map_or_else(String::new,|n|n.to_string_lossy().into())}
impl Engine{
    pub fn new()->Self{
        let snapshot=Arc::new(Mutex::new(Snapshot::default()));
        let stop=Arc::new(AtomicBool::new(false));let finish=Arc::new(AtomicBool::new(false));let paused=Arc::new(AtomicBool::new(false));let interim=Arc::new(AtomicBool::new(true));let retry=Arc::new(AtomicU64::new(0));let (control,rx)=bounded(8);
        let s=snapshot.clone();let cancel=stop.clone();let drain=finish.clone();let pause=paused.clone();let live_interim=interim.clone();let again=retry.clone();let live=Arc::new(LiveLink::new());let link=live.clone();
        let coordinator=thread::spawn(move||{
            let mut session:Option<Session>=None;
            while let Ok(command)=rx.recv(){
                // Old workers are reaped before any replacement is loaded.
                link.clear();
                drop(session.take());
                {let mut s=s.lock().unwrap();s.running=false;s.loading=false;s.finishing=false;s.asr_pid=0;s.translation_pid=0;s.loaded.clear();s.voice=false;s.asr_busy=false;s.translating=false;s.rms=0.;}
                pause.store(false,Ordering::Release);
                match command{
                    Control::Quit=>break,
                    Control::Vad(_)|Control::Words(_)|Control::Retry=>unreachable!(),
                    Control::Stop=>{s.lock().unwrap().phase=Phase::Stopped;},
                    start @ (Control::Start(_)|Control::File(_,_))=>{
                        let (cfg,file)=match start{Control::File(cfg,p)=>(cfg,Some(p)),Control::Start(cfg)=>(cfg,None),_=>unreachable!()};
                        cancel.store(false,Ordering::Release);drain.store(false,Ordering::Release);
                        live_interim.store(cfg.subtitles.interim,Ordering::Release);
                        again.store(0,Ordering::Release);
                        match Session::start(cfg,file,cancel.clone(),drain.clone(),pause.clone(),live_interim.clone(),again.clone(),s.clone()){
                            Ok(value)=>{link.attach(&value);session=Some(value);},
                            Err(error)=>{let mut snapshot=s.lock().unwrap();let key=if snapshot.phase==Phase::LoadingTranslation{"translation_load"}else{"asr_load"};if format!("{error:#}")!="Cancelled"{snapshot.fail(key,format!("{error:#}"));snapshot.phase=Phase::Failed;}snapshot.loading=false;snapshot.running=false;snapshot.asr_pid=0;snapshot.translation_pid=0;snapshot.loaded.clear();}
                        }
                    },
                    Control::Translate(cfg,text)=>{
                        cancel.store(false,Ordering::Release);
                        {let mut state=s.lock().unwrap();state.loading=true;state.clear_error();state.latest_id=0;state.source(1,text.clone());state.phase=Phase::Testing;}
                        let result=(||->Result<()>{
                            let rt=tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                            let translator=rt.block_on(Translator::start(cfg.translation.clone(),&cancel))?;
                            s.lock().unwrap().translation_pid=translator.pid();
                            let token=Cancellation{stop:cancel.clone(),latest:Arc::new(AtomicU64::new(1)),id:1,hold:true};
                            rt.block_on(translator.translate(&text,&VecDeque::new(),&token,|text,first|{let mut state=s.lock().unwrap();state.translation(1,text.into());state.first_token_ms=first;}))?;
                            Ok(())
                        })();
                        let mut state=s.lock().unwrap();state.loading=false;state.translation_pid=0;
                        match result{Ok(())=>state.phase=Phase::TestDone,Err(e)=>{state.fail("translation_test",format!("{e:#}"));state.phase=Phase::TestFailed;}}
                    }
                }
            }
        });
        Self{snapshot,control,stop,paused,interim,finish,coordinator:Mutex::new(Some(coordinator)),live,retry}
    }
    pub fn send(&self,command:Control)->Result<()>{
        match command{
            Control::Vad(audio)=>{self.live.apply_audio(audio);Ok(())}
            Control::Words(words)=>{
                self.live.apply_words(words);
                // A failed sentence should be tried again with the new language, glossary or wording.
                if self.snapshot.lock().unwrap().running{self.retry.fetch_add(1,Ordering::Release);}
                Ok(())
            }
            Control::Retry=>{
                // A live failure should be tried again without unloading the models or stopping capture.
                self.snapshot.lock().unwrap().clear_error();
                self.retry.fetch_add(1,Ordering::Release);
                Ok(())
            }
            command=>{
                // Loading still cancels at once. A running session finishes the last sentence before the workers stop.
                let drain={let state=self.snapshot.lock().unwrap();matches!(command,Control::Stop)&&state.running&&!state.loading};
                if drain{self.finish.store(true,Ordering::Release);self.snapshot.lock().unwrap().finishing=true;}
                else{
                    // Workers watch this flag, including while a model is still loading. It must be set
                    // before the command is queued: the coordinator clears the flag when the next session starts.
                    self.stop.store(true,Ordering::Release);
                }
                if let Err(_)=self.control.try_send(command){
                    // Nothing was queued, so the session that is still running must be allowed to continue.
                    if drain{self.finish.store(false,Ordering::Release);self.snapshot.lock().unwrap().finishing=false;}else{self.stop.store(false,Ordering::Release);}
                    anyhow::bail!("Another model operation is pending. Wait for it to finish");
                }
                Ok(())
            }
        }
    }
}
impl Engine{
    /// Stops the session, reaps both workers and joins the coordinator. Safe to call twice.
    pub fn shutdown(&self){
        let Some(thread)=self.coordinator.lock().unwrap().take() else{return};
        let (running,loading)={let state=self.snapshot.lock().unwrap();(state.running,state.loading)};
        // Quitting a live session keeps the last sentence. Model loading still cancels at once.
        if running&&!loading{self.finish.store(true,Ordering::Release);self.snapshot.lock().unwrap().finishing=true;}
        else{self.stop.store(true,Ordering::Release);}
        let _=self.control.send(Control::Quit);
        let _=thread.join();
    }
}
impl Drop for Engine{fn drop(&mut self){self.shutdown();}}
impl Session{
    fn start(cfg:Config,file:Option<PathBuf>,stop:Arc<AtomicBool>,finish:Arc<AtomicBool>,paused:Arc<AtomicBool>,interim_live:Arc<AtomicBool>,retry:Arc<AtomicU64>,s:Shared)->Result<Self>{
        cfg.validate()?;
        // Automatic recognition can hear any language, so translation must not assume one.
        let mut cfg=cfg;if cfg.asr.language=="auto"{cfg.translation.source_lang="auto".into();}
        {let mut state=s.lock().unwrap();state.loading=true;state.finishing=false;state.clear_error();state.latest_id=0;state.source.clear();state.target.clear();state.interim.clear();state.interim_target.clear();state.changed=None;state.translations.clear();state.revisions.clear();state.file_test=file.is_some();state.file_done=false;state.record_failed=false;state.backlog=0;state.translation_backlog=0;state.phase=if file.is_some(){Phase::Testing}else{Phase::LoadingAsr};}
        let mut worker=Worker::start(&cfg.asr,&stop)?;
        {let mut state=s.lock().unwrap();state.asr_pid=worker.pid();state.model_info=worker.model.to_string();state.actual_asr=worker.model["architecture"].as_str().unwrap_or("see model info").into();state.loaded.push(file_name(&cfg.asr.model));state.phase=Phase::LoadingTranslation;}
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let translator=if cfg.translation.enabled{Some(rt.block_on(Translator::start(cfg.translation.clone(),&stop))?)}else{None};
        {let mut state=s.lock().unwrap();state.translation_pid=translator.as_ref().map_or(0,Translator::pid);if translator.is_some()&&cfg.translation.local{state.loaded.push(file_name(&cfg.translation.model));}state.running=true;state.loading=false;state.phase=if file.is_some(){Phase::Testing}else{Phase::Listening};}
        let (segment_tx,segment_rx)=bounded::<Segment>(2);
        // At most one provisional job waits; a newer one replaces it.
        let (partial_tx,partial_rx)=bounded::<Segment>(1);let discard_partial=partial_rx.clone();let interim_flag=interim_live;
        let (translation_tx,translation_rx)=bounded::<(u64,String,Instant,Instant)>(8);
        let latest=Arc::new(AtomicU64::new(0));let mut threads=Vec::new();
        let capture_done=Arc::new(AtomicBool::new(false));let asr_done=Arc::new(AtomicBool::new(false));let translation_done=Arc::new(AtomicBool::new(cfg.translation.enabled==false));
        let words=Arc::new(Mutex::new(LiveWords::from_config(&cfg)));
        if let Some(mut translator)=translator{
            let s=s.clone();let stop=stop.clone();let finish=finish.clone();let latest=latest.clone();let settings=cfg.translation.clone();let live_words=words.clone();let asr_done=asr_done.clone();let translation_done=translation_done.clone();let translation_left=translation_rx.clone();let translation_retry=retry.clone();
            threads.push(thread::spawn(move||{
                type Hist=VecDeque<(String,String)>;
                let mut history:Hist=VecDeque::new();
                let mut history_ids=VecDeque::new();
                let mut last_interim=String::new();
                let mut prev:Option<(u64,String,Hist,String)>=None;
                let mut todo:Option<(u64,String,Hist,String,String,u64)>=None;
                // A sentence shown early comes again with the same id when speech continued after the pause.
                let mut last_id=0u64;
                // Turning translation back on should translate the line already on screen.
                let mut recover_seen=0u64;
                let mut seen_request=LiveWords::default();
                let mut seen_ready=false;
                // The early copy of a sentence can come back unchanged. Translating it twice only flickers.
                let mut last_ok:Option<(u64,String)>=None;
                // The sentence whose translation failed, so Retry can translate it without replacing a later line.
                let mut failed_job:Option<(u64,String,Instant,Instant)>=None;
                let mut seen_retry=translation_retry.load(Ordering::Acquire);
                while !stop.load(Ordering::Relaxed){
                    let retry_now=translation_retry.load(Ordering::Acquire);
                    if finish.load(Ordering::Relaxed)&&asr_done.load(Ordering::Acquire)&&translation_left.is_empty()&&retry_now==seen_retry{break;}
                    // A failed line should be tried again after the user changes the language, glossary or wording settings.
                    let live_now=live_words.lock().unwrap().clone();
                    if seen_ready&&(live_now.source_lang!=seen_request.source_lang||live_now.target_lang!=seen_request.target_lang||live_now.glossary!=seen_request.glossary||live_now.context!=seen_request.context||live_now.temperature!=seen_request.temperature||live_now.max_tokens!=seen_request.max_tokens){
                        let mut state=s.lock().unwrap();
                        if state.error_key=="translation"{state.clear_error();}
                    }
                    seen_request=live_now;seen_ready=true;
                    let retry_job=if retry_now!=seen_retry{seen_retry=retry_now;failed_job.take()}else{None};
                    let (id,source,onset,ended)=if let Some(job)=retry_job{todo=None;recover_seen=0;job}else{match translation_rx.recv_timeout(Duration::from_millis(100)){Ok(job)=>{todo=None;recover_seen=0;job},Err(_)=>{
                        // Idle: translate the previous sentence again, now that the one after it is known.
                        // New sentences always come first: skip the extra pass while latency is already high or audio is waiting.
                        let live=live_words.lock().unwrap().clone();
                        let busy={let st=s.lock().unwrap();st.after_speech_ms>1200.||st.backlog>0||st.asr_busy};
                        // Stopping keeps the last finished translation and skips extra passes that only improve wording.
                        let draining=finish.load(Ordering::Relaxed);
                        if draining||busy||!live.enabled||!live.refine{todo=None;}
                        if let Some((pid,psrc,phist,ptarget,next,nid))=todo.take(){
                            let cancel=Cancellation{stop:stop.clone(),latest:latest.clone(),id:nid,hold:false};
                            let extra=refine_note(&live.target_lang,&next);
                            translator.apply_words(&live.glossary,&live.context);
                            translator.apply_request(&live.source_lang,&live.target_lang,live.temperature,live.max_tokens,live.history_turns);
                            s.lock().unwrap().translating=true;
                            let refined=rt.block_on(translator.translate_with(&psrc,&phist,&cancel,|_,_|{},&extra));
                            s.lock().unwrap().translating=false;
                            if let Ok((new,_))=refined{
                                let new=new.trim().to_string();
                                if !cancel.cancelled()&&!new.is_empty()&&new!=ptarget{
                                    if let Some(index)=history_ids.iter().rposition(|seen|*seen==pid){history[index].1=new.chars().take(4096).collect();}
                                    let mut state=s.lock().unwrap();state.revisions.push((pid,psrc,new));state.revised+=1;
                                }
                            }
                        }
                        // Provisional translation of the sentence still being spoken, only when nothing else is waiting.
                        if !draining&&live.interim&&live.enabled&&!busy{
                            let (pid,text)={let st=s.lock().unwrap();(st.interim_id,st.interim.clone())};
                            let now=latest.load(Ordering::Acquire);
                            if !text.is_empty()&&pid>now&&text!=last_interim{
                                let cancel=Cancellation{stop:stop.clone(),latest:latest.clone(),id:now,hold:false};
                                translator.apply_words(&live.glossary,&live.context);
                                translator.apply_request(&live.source_lang,&live.target_lang,live.temperature,live.max_tokens,live.history_turns);
                                match rt.block_on(translator.translate(&text,&history,&cancel,|t,_|{let mut st=s.lock().unwrap();if st.interim==text{st.interim_target=t.into();}})){
                                    Ok(_)=>last_interim=text,
                                    Err(_)=>{
                                        last_interim.clear();
                                        if settings.local&&!translator.alive()&&!stop.load(Ordering::Relaxed){
                                            drop(translator);
                                            match rt.block_on(Translator::start(settings.clone(),&stop)){
                                                Ok(new)=>{translator=new;translator.apply_words(&live.glossary,&live.context);translator.apply_request(&live.source_lang,&live.target_lang,live.temperature,live.max_tokens,live.history_turns);s.lock().unwrap().translation_pid=translator.pid();}
                                                Err(e)=>{let mut state=s.lock().unwrap();state.fail("translation_load",format!("Translation restart failed: {e:#}"));state.phase=Phase::Failed;state.running=false;stop.store(true,Ordering::Release);break;}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if live.enabled{
                            let (rid,rsource,rtarget,failed,busy_now)={let st=s.lock().unwrap();(st.latest_id,st.source.clone(),st.target.clone(),st.error_key=="translation",st.translating)};
                            if rid>0&&!rsource.is_empty()&&rtarget.is_empty()&&!failed&&!busy_now&&translation_rx.is_empty(){
                                if recover_seen==rid{let now=Instant::now();recover_seen=0;(rid,rsource,now,now)}
                                else{recover_seen=rid;continue}
                            }else{recover_seen=0;continue}
                        }else{recover_seen=0;continue}
                    }}};
                    let live=live_words.lock().unwrap().clone();
                    if !live.enabled{continue;}
                    if last_ok.as_ref().is_some_and(|(done,text)|*done==id&&*text==source){continue;}
                    let cancel=Cancellation{stop:stop.clone(),latest:latest.clone(),id,hold:true};
                    translator.apply_words(&live.glossary,&live.context);
                    translator.apply_request(&live.source_lang,&live.target_lang,live.temperature,live.max_tokens,live.history_turns);
                    s.lock().unwrap().translating=true;
                    let mut result=rt.block_on(async{
                        tokio::select!{_=tokio::time::sleep(Duration::from_millis(live.debounce_ms as u64))=>{},_=cancel.wait()=>return Err(anyhow::anyhow!("Cancelled"))}
                        translator.translate(&source,&history,&cancel,|target,first|{let mut state=s.lock().unwrap();if state.accept_translation(id,&source,target.into()){state.first_token_ms=first;state.full_ms=onset.elapsed().as_secs_f64()*1000.;state.after_speech_ms=ended.elapsed().as_secs_f64()*1000.;}}).await
                    });
                    s.lock().unwrap().translating=false;
                    // A failed sentence is tried once more while it is still the current line, so a brief translator error does not leave the source untranslated.
                    if result.is_err()&&!cancel.cancelled(){
                        if let Err(error)=&result{s.lock().unwrap().fail("translation",format!("{error:#}"));}
                        if settings.local&&!translator.alive(){
                            drop(translator);
                            match rt.block_on(Translator::start(settings.clone(),&stop)){
                                Ok(new)=>{translator=new;translator.apply_words(&live.glossary,&live.context);translator.apply_request(&live.source_lang,&live.target_lang,live.temperature,live.max_tokens,live.history_turns);s.lock().unwrap().translation_pid=translator.pid();},
                                Err(e)=>{let mut state=s.lock().unwrap();state.fail("translation_load",format!("Translation restart failed: {e:#}"));state.phase=Phase::Failed;state.running=false;stop.store(true,Ordering::Release);break;}
                            }
                        }
                        if !cancel.cancelled(){
                            s.lock().unwrap().translating=true;
                            result=rt.block_on(translator.translate(&source,&history,&cancel,|target,first|{let mut state=s.lock().unwrap();if state.accept_translation(id,&source,target.into()){state.first_token_ms=first;state.full_ms=onset.elapsed().as_secs_f64()*1000.;state.after_speech_ms=ended.elapsed().as_secs_f64()*1000.;}}));
                            s.lock().unwrap().translating=false;
                            if let Err(error)=&result{if !cancel.cancelled(){s.lock().unwrap().fail("translation",format!("{error:#}"));}}
                        }
                    }
                    match result{
                        Ok((target,_))=>{if !cancel.cancelled(){failed_job=None;last_ok=Some((id,source.clone()));{let mut state=s.lock().unwrap();state.remember_translation(id,&source,target.clone());state.latencies.push_back(ended.elapsed().as_secs_f64()*1000.);while state.latencies.len()>500{state.latencies.pop_front();}}
                            {let mut state=s.lock().unwrap();if state.error_key=="translation"{state.clear_error();}}
                            let again=id==last_id;last_id=id;if again{history.pop_back();history_ids.pop_back();}
                            let before=history.clone();history.push_back((source.chars().take(4096).collect(),target.chars().take(4096).collect()));history_ids.push_back(id);while history.len()>live.history_turns{history.pop_front();history_ids.pop_front();}
                            if live.refine{if !again{if let Some((pid,psrc,phist,ptarget))=prev.take(){todo=Some((pid,psrc,phist,ptarget,source.clone(),id));}}prev=Some((id,source.clone(),before,target.trim().to_string()));}}},
                        Err(_)=>{if !stop.load(Ordering::Relaxed){failed_job=Some((id,source,onset,ended));}}
                    }
                }
                translation_done.store(true,Ordering::Release);
            }));
        }
        let audio_settings=Arc::new(Mutex::new(cfg.audio.clone()));let live_audio=audio_settings.clone();
        let capture_stop=stop.clone();let capture_finish=finish.clone();let capture_state=s.clone();let translation_left=translation_tx.clone();let capture_done_flag=capture_done.clone();
        threads.push(thread::spawn(move||{
            struct Done(Arc<AtomicBool>);
            impl Drop for Done{fn drop(&mut self){self.0.store(true,Ordering::Release);}}
            let _done=Done(capture_done_flag);
            let seq=AtomicU64::new(0);let mut sent=0usize;
            // Hold finished speech until the recognizer can take it. Dropping the oldest line loses what was just said.
            let overflow=std::cell::RefCell::new(VecDeque::<Segment>::new());
            let drain=||{
                let mut waiting=overflow.borrow_mut();
                while let Some(segment)=waiting.front().cloned(){
                    match segment_tx.try_send(segment){
                        Ok(())=>{waiting.pop_front();}
                        Err(crossbeam_channel::TrySendError::Full(_))=>break,
                        Err(_)=>{waiting.clear();break;}
                    }
                }
                capture_state.lock().unwrap().backlog=segment_tx.len()+waiting.len();
            };
            let submit=|mut segment:Segment|{
                if segment.id==0{segment.id=seq.fetch_add(1,Ordering::Relaxed)+1;}
                overflow.borrow_mut().push_back(segment);
                drain();
            };
            if let Some(file)=file{
                match audio::read_wav(&file){
                    Ok(audio)=>{
                        // Use the same pauses and length limit as live capture, so a long file is not one giant request.
                        for mut segment in audio::file_segments(&audio,&cfg.audio){
                            if capture_stop.load(Ordering::Relaxed){break;}
                            // Pause holds the rest of the file. The sentence already handed over still finishes.
                            while paused.load(Ordering::Relaxed)&&!capture_stop.load(Ordering::Relaxed)&&!capture_finish.load(Ordering::Relaxed){thread::sleep(Duration::from_millis(40));}
                            if capture_stop.load(Ordering::Relaxed)||capture_finish.load(Ordering::Relaxed){break;}
                            if segment.id==0{segment.id=seq.fetch_add(1,Ordering::Relaxed)+1;}
                            // A stop finishes the sentence already cut from the file, then leaves the rest unread.
                            loop{
                                if capture_stop.load(Ordering::Relaxed){break;}
                                match segment_tx.send_timeout(segment,Duration::from_millis(50)){
                                    Ok(())=>break,
                                    Err(crossbeam_channel::SendTimeoutError::Timeout(waiting))=>segment=waiting,
                                    Err(_)=>break,
                                }
                            }
                            capture_state.lock().unwrap().backlog=segment_tx.len();
                            if capture_finish.load(Ordering::Relaxed){break;}
                        }
                    },
                    Err(error)=>capture_state.lock().unwrap().fail("file",format!("{error:#}"))
                }
                // Wait until recognition and translation settle. A long file must not be cut off by a wall clock tied to its length.
                let stall=Duration::from_secs(cfg.asr.timeout_s.saturating_add(180));
                let mut saw_busy=false;let mut idle_since=None;let mut quiet_since=Instant::now();
                let mut seen=(0u64,String::new(),String::new(),false,false);
                while !capture_stop.load(Ordering::Relaxed)&&!capture_finish.load(Ordering::Relaxed){
                    // A pause after the last queued sentence must not look like the file has finished.
                    if paused.load(Ordering::Relaxed){idle_since=None;quiet_since=Instant::now();thread::sleep(Duration::from_millis(40));continue;}
                    let state=capture_state.lock().unwrap();
                    saw_busy|=state.asr_busy||state.translating||state.latest_id>0||!state.source.is_empty();
                    // A first translation error is retried. Only a failed session or an unreadable file ends the test.
                    let failed=state.phase==crate::pipeline::Phase::Failed||state.error_key=="file";
                    let working=state.asr_busy||state.translating||!segment_tx.is_empty()||!translation_left.is_empty()||state.translation_backlog>0;
                    let idle=saw_busy&&!working;
                    let mark=(state.latest_id,state.source.clone(),state.target.clone(),state.asr_busy,state.translating);
                    drop(state);
                    if failed{break;}
                    if mark!=seen{seen=mark;quiet_since=Instant::now();}
                    else if working&&quiet_since.elapsed()>=stall{capture_state.lock().unwrap().fail("file","File recognition stopped responding".into());break;}
                    if idle||(!saw_busy&&!working){let since=*idle_since.get_or_insert_with(Instant::now);if since.elapsed()>=Duration::from_millis(400){break;}}
                    else{idle_since=None;}
                    thread::sleep(Duration::from_millis(40));
                }
                capture_state.lock().unwrap().file_done=true;
                return;
            }
            while !capture_stop.load(Ordering::Relaxed)&&!capture_finish.load(Ordering::Relaxed){
                // Device selection is read live, so switching sources reopens capture without reloading models.
                let capture_cfg=live_audio.lock().unwrap().clone();
                let mut segmenter=Segmenter::new(capture_cfg.clone());
                let mut gain=audio::Gain::default();
                let mut recorder:Option<(hound::WavWriter<std::io::BufWriter<std::fs::File>>,Instant)>=None;
                // Id of the segment already sent early, which its final version keeps.
                let mut pending:Option<u64>=None;
                let changed=||{let a=live_audio.lock().unwrap();a.device!=capture_cfg.device||a.microphone!=capture_cfg.microphone||a.process!=capture_cfg.process||a.mix_mic!=capture_cfg.mix_mic||a.mic_device!=capture_cfg.mic_device};
                let result=audio::capture(&capture_cfg,&capture_stop,&capture_finish,&changed,|chunk,now|{
                    if paused.load(Ordering::Relaxed){
                        if segmenter.active(){if let Some(mut segment)=segmenter.flush(now){segment.id=pending.take().unwrap_or(0);submit(segment);}segmenter=Segmenter::new(live_audio.lock().unwrap().clone());}pending=None;
                        // Pause does not record the speech, but the file must stay as long as the session so later lines still line up.
                        let (want_record,dir)={let a=live_audio.lock().unwrap();(a.record,a.record_dir.clone())};
                        if want_record&&recorder.is_none()&&!dir.as_os_str().is_empty(){
                            let t=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0,|d|d.as_millis());
                            let spec=hound::WavSpec{channels:1,sample_rate:16000,bits_per_sample:16,sample_format:hound::SampleFormat::Int};
                            let made=std::fs::create_dir_all(&dir).map_err(|e|e.to_string()).and_then(|_|hound::WavWriter::create(dir.join(format!("sonivra-audio-{t}.wav")),spec).map_err(|e|e.to_string()));
                            match made{Ok(w)=>recorder=Some((w,Instant::now())),Err(e)=>{live_audio.lock().unwrap().record=false;let mut state=capture_state.lock().unwrap();state.record_failed=true;state.fail("record",format!("WAV recording: {e}"));}}
                        }
                        if !want_record{recorder=None;}
                        let mut record_error=None;
                        if let Some((w,flushed))=&mut recorder{
                            for _ in 0..chunk.len(){if let Err(error)=w.write_sample(0i16){record_error=Some(error.to_string());break;}}
                            if record_error.is_none()&&flushed.elapsed()>=Duration::from_secs(5){if let Err(error)=w.flush(){record_error=Some(error.to_string());}else{*flushed=Instant::now();}}
                        }
                        if let Some(error)=record_error{recorder=None;live_audio.lock().unwrap().record=false;let mut state=capture_state.lock().unwrap();state.record_failed=true;state.fail("record",format!("WAV recording: {error}"));}
                        let mut state=capture_state.lock().unwrap();state.rms=0.;state.voice=false;return;
                    }
                    let mut chunk=chunk.to_vec();gain.apply(&mut chunk);let chunk=chunk.as_slice();
                    let (want_record,dir)={let a=live_audio.lock().unwrap();(a.record,a.record_dir.clone())};
                    // Everything that is recognized, silence included, so the file lines up with the transcript.
                    if want_record&&recorder.is_none()&&!dir.as_os_str().is_empty(){
                        let t=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0,|d|d.as_millis());
                        let spec=hound::WavSpec{channels:1,sample_rate:16000,bits_per_sample:16,sample_format:hound::SampleFormat::Int};
                        let made=std::fs::create_dir_all(&dir).map_err(|e|e.to_string()).and_then(|_|hound::WavWriter::create(dir.join(format!("sonivra-audio-{t}.wav")),spec).map_err(|e|e.to_string()));
                        match made{Ok(w)=>recorder=Some((w,Instant::now())),Err(e)=>{live_audio.lock().unwrap().record=false;let mut state=capture_state.lock().unwrap();state.record_failed=true;state.fail("record",format!("WAV recording: {e}"));}}
                    }
                    if !want_record{recorder=None;}
                    let mut record_error=None;
                    if let Some((w,flushed))=&mut recorder{
                        for s in chunk{if let Err(error)=w.write_sample((s.clamp(-1.,1.)*32767.) as i16){record_error=Some(error.to_string());break;}}
                        if record_error.is_none()&&flushed.elapsed()>=Duration::from_secs(5){if let Err(error)=w.flush(){record_error=Some(error.to_string());}else{*flushed=Instant::now();}}
                    }
                    if let Some(error)=record_error{recorder=None;live_audio.lock().unwrap().record=false;let mut state=capture_state.lock().unwrap();state.record_failed=true;state.fail("record",format!("WAV recording: {error}"));}
                    segmenter.update(&live_audio.lock().unwrap());
                    let segment=segmenter.feed(chunk,now);
                    {let mut state=capture_state.lock().unwrap();state.audio_frames+=chunk.len() as u64;state.rms=(chunk.iter().map(|x|x*x).sum::<f32>()/chunk.len() as f32).sqrt();state.voice=segmenter.active();}
                    drain();
                    let idle=!capture_state.lock().unwrap().asr_busy&&segment_tx.is_empty()&&overflow.borrow().is_empty();
                    if let Some(mut segment)=segment{segment.id=pending.take().unwrap_or(0);submit(segment);sent=0;}
                    // Recognize at a short pause, unless recognition is already behind.
                    else if idle&&let Some(mut early)=segmenter.peek(now){
                        early.id=*pending.get_or_insert_with(||seq.fetch_add(1,Ordering::Relaxed)+1);submit(early);
                    }
                    // Every 0.8 s of new speech, recognise what has been said so far.
                    else if interim_flag.load(Ordering::Relaxed)&&pending.is_none()&&segmenter.active(){let a=segmenter.pending();if a.len()<sent{sent=0;}if a.len()>=12800&&a.len()>=sent+12800{sent=a.len();
                        let job=Segment{id:seq.load(Ordering::Relaxed)+1,audio:a.to_vec(),onset:now,ended:now,submitted:now};
                        if let Err(crossbeam_channel::TrySendError::Full(job))=partial_tx.try_send(job){let _=discard_partial.try_recv();let _=partial_tx.try_send(job);}}}
                    if !segmenter.active(){pending=None;}
                },|device|{let mut state=capture_state.lock().unwrap();state.device=device.into();if state.phase==Phase::Reconnecting{state.phase=Phase::Listening;if state.error_key=="audio"{state.clear_error();}}});
                if let Some(mut segment)=segmenter.flush(Instant::now()){segment.id=pending.take().unwrap_or(0);submit(segment);}
                // A stop should still hand every finished sentence to the recognizer.
                while !overflow.borrow().is_empty()&&!capture_stop.load(Ordering::Relaxed){drain();if overflow.borrow().is_empty(){break;}thread::sleep(Duration::from_millis(10));}
                if let Err(error)=result{if !capture_stop.load(Ordering::Relaxed)&&!capture_finish.load(Ordering::Relaxed){let mut state=capture_state.lock().unwrap();state.fail("audio",format!("{error:#}"));state.phase=Phase::Reconnecting;state.voice=false;}}
                if capture_finish.load(Ordering::Relaxed){break;}
                for _ in 0..10{if capture_stop.load(Ordering::Relaxed)||capture_finish.load(Ordering::Relaxed){break;}thread::sleep(Duration::from_millis(100));}
            }
        }));
        let timeout_s=cfg.asr.timeout_s;
        let asr_stop=stop.clone();let asr_finish=finish.clone();let asr_state=s.clone();let live_words=words.clone();let asr_capture_done=capture_done.clone();let asr_done_flag=asr_done.clone();let asr_segments=segment_rx.clone();let asr_retry=retry;
        threads.push(thread::spawn(move||{
            struct Done(Arc<AtomicBool>);
            impl Drop for Done{fn drop(&mut self){self.0.store(true,Ordering::Release);}}
            let _done=Done(asr_done_flag);
            let mut asr=cfg.asr.clone();
            // The end of what was just recognized, so names and the topic carry into the next segment.
            let mut before=String::new();
            // `before` without the last segment, for when that segment comes again after an early version.
            let (mut base,mut last)=(String::new(),0u64);
            // Translations wait here instead of dropping an older sentence when the translator is behind.
            let mut translation_wait=VecDeque::<(u64,String,Instant,Instant)>::new();
            // Kept so Retry can recognize the sentence that failed, until a later sentence replaces it.
            let mut failed:Option<Segment>=None;
            let mut seen_retry=asr_retry.load(Ordering::Acquire);
            while !asr_stop.load(Ordering::Relaxed){
                while let Some(job)=translation_wait.front().cloned(){
                    match translation_tx.try_send(job){
                        Ok(())=>{translation_wait.pop_front();}
                        Err(crossbeam_channel::TrySendError::Full(_))=>break,
                        Err(_)=>{translation_wait.clear();break;}
                    }
                }
                asr_state.lock().unwrap().translation_backlog=translation_wait.len()+translation_tx.len();
                let retry_now=asr_retry.load(Ordering::Acquire);
                if asr_finish.load(Ordering::Relaxed)&&asr_capture_done.load(Ordering::Acquire)&&asr_segments.is_empty()&&translation_wait.is_empty()&&retry_now==seen_retry{break;}
                let vocabulary={let words=live_words.lock().unwrap();asr.prompt=words.prompt.clone();asr.language=words.language.clone();crate::config::Vocabulary::parse(&words.glossary)};
                // Finished segments always go first; provisional jobs only use idle time.
                let again=if retry_now!=seen_retry{seen_retry=retry_now;failed.take().filter(|segment|asr_state.lock().unwrap().latest_id<segment.id)}else{None};
                let segment=if let Some(segment)=again{segment}else{match segment_rx.recv_timeout(Duration::from_millis(20)){Ok(segment)=>segment,Err(_)=>{
                    let Ok(job)=partial_rx.try_recv() else{continue};
                    if asr_finish.load(Ordering::Relaxed)||asr_state.lock().unwrap().latest_id>=job.id||!segment_rx.is_empty(){continue;}
                    if let Ok(text)=worker.transcribe(job.id|1<<63,&job.audio,&asr,&vocabulary.terms,&before,&asr_stop){if text.chars().any(char::is_alphanumeric){asr_state.lock().unwrap().partial(job.id,vocabulary.fix(&text));}}
                    else if !asr_stop.load(Ordering::Relaxed)&&!worker.alive(){
                        drop(worker);
                        match Worker::start(&asr,&asr_stop){
                            Ok(new)=>{worker=new;asr_state.lock().unwrap().asr_pid=worker.pid();}
                            Err(error)=>{let mut state=asr_state.lock().unwrap();state.fail("asr_load",format!("ASR restart failed: {error:#}"));state.phase=Phase::Failed;state.running=false;asr_stop.store(true,Ordering::Release);break;}
                        }
                    }
                    continue}}};
                let started=Instant::now();asr_state.lock().unwrap().asr_busy=true;
                let context=if segment.id==last{base.clone()}else{before.clone()};
                let mut result=worker.transcribe(segment.id,&segment.audio,&asr,&vocabulary.terms,&context,&asr_stop).map(|t|vocabulary.fix(&t));
                // One more try while the recognizer is still up, so a brief error does not drop the sentence.
                if result.is_err()&&!asr_stop.load(Ordering::Relaxed)&&worker.alive(){result=worker.transcribe(segment.id,&segment.audio,&asr,&vocabulary.terms,&context,&asr_stop).map(|t|vocabulary.fix(&t));}
                if result.is_err()&&!asr_stop.load(Ordering::Relaxed)&&!worker.alive(){
                    drop(worker);
                    match Worker::start(&asr,&asr_stop){
                        Ok(new)=>{worker=new;asr_state.lock().unwrap().asr_pid=worker.pid();result=worker.transcribe(segment.id,&segment.audio,&asr,&vocabulary.terms,&context,&asr_stop).map(|t|vocabulary.fix(&t));},
                        Err(error)=>{let mut state=asr_state.lock().unwrap();state.fail("asr_load",format!("ASR restart failed: {error:#}"));state.phase=Phase::Failed;state.asr_busy=false;state.running=false;asr_stop.store(true,Ordering::Release);break;}
                    }
                }
                asr_state.lock().unwrap().asr_busy=false;
                match result{
                    Ok(text) if text.chars().any(char::is_alphanumeric)=>{
                        failed=None;
                        latest.store(segment.id,Ordering::Release);if segment.id!=last{base=before.clone();last=segment.id;}before=crate::worker::recent(&base,&text);
                        let mut state=asr_state.lock().unwrap();state.source(segment.id,text.clone());state.asr_ms=started.elapsed().as_secs_f64()*1000.;state.full_ms=segment.onset.elapsed().as_secs_f64()*1000.;state.after_speech_ms=segment.ended.elapsed().as_secs_f64()*1000.;state.endpoint_ms=segment.submitted.saturating_duration_since(segment.ended).as_secs_f64()*1000.;state.queue_ms=started.saturating_duration_since(segment.submitted).as_secs_f64()*1000.;state.backlog=segment_rx.len();if state.error_key=="asr"{state.clear_error();}drop(state);
                        if cfg.translation.enabled&&live_words.lock().unwrap().enabled{
                            translation_wait.push_back((segment.id,text,segment.onset,segment.ended));
                            while let Some(job)=translation_wait.front().cloned(){
                                match translation_tx.try_send(job){
                                    Ok(())=>{translation_wait.pop_front();}
                                    Err(crossbeam_channel::TrySendError::Full(_))=>break,
                                    Err(_)=>{translation_wait.clear();break;}
                                }
                            }
                            asr_state.lock().unwrap().translation_backlog=translation_wait.len()+translation_tx.len();
                        }
                    },
                    Ok(_)=>{failed=None;let mut state=asr_state.lock().unwrap();if segment.id>=state.interim_id{state.interim.clear();state.interim_target.clear();}},Err(error)=>{if !asr_stop.load(Ordering::Relaxed){failed=Some(segment);asr_state.lock().unwrap().fail("asr",format!("{error:#}"));}}
                }
            }
        }));
        // A stop must outlast one recognition timeout and the translation that follows it.
        let drain_for=Duration::from_secs(timeout_s.saturating_add(180));
        Ok(Self{stop,finish,audio_settings,words,threads,capture_done,asr_done,translation_done,drain_for})
    }
}
fn refine_note(target:&str,next:&str)->String{
    match target{
        "ja"=>format!("\n次の文（文脈の参考のみ。翻訳しないこと）：{next}"),
        "zh-hant"|"zh-hans"|"zh"=>format!("\n下一句（只作上下文參考，不要翻譯）：{next}"),
        _=>format!("\nNext sentence (context only; do not translate): {next}"),
    }
}
