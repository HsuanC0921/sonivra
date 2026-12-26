use anyhow::{Result,Context,bail};
use serde_json::{json,Value};
use std::{collections::VecDeque,path::PathBuf,sync::{Arc,atomic::{AtomicBool,AtomicU64}},time::{Instant,Duration}};
use crate::{audio,config::Config,metrics,pipeline::Cancellation,translation::Translator,worker::Worker};
fn file_segments(audio:&[f32],cfg:&crate::config::Audio)->Vec<Vec<f32>>{
    audio::file_segments(audio,cfg).into_iter().map(|segment|segment.audio).collect()
}
fn flag<'a>(args:&'a[String],name:&str)->Option<&'a str>{args.iter().position(|s|s==name).and_then(|i|args.get(i+1)).map(String::as_str)}
pub fn run(args:&[String],cfg:&Config,data_home:&std::path::Path)->Result<Option<Value>>{
    if args.iter().any(|s|s=="--hardware"){let hardware=crate::hardware::detect()?;return Ok(Some(json!({"recommendation":crate::hardware::recommend(&hardware,cfg.gpu_reserve_mb,0,&cfg.asr.language),"hardware":hardware})));}
    if let Some(name)=flag(args,"--download-model"){
        let model=crate::models::catalog().into_iter().find(|m|m.file==name).context("Choose a filename from catalog.json")?;
        eprintln!("Downloading {} ({:.2} GB), license {}",model.file,model.size as f64/1e9,model.license);
        let path=crate::models::download(&model,&data_home.join("models"),&AtomicBool::new(false),|_,_|{})?;
        return Ok(Some(json!({"downloaded":path,"sha256":model.sha256,"verified":true})));
    }
    if let Some(variant)=flag(args,"--install-runtimes"){
        let variant=match variant{"cuda"=>"llama","vulkan"=>"llama-vulkan","cpu"=>"llama-cpu",_=>bail!("Choose cuda, vulkan or cpu")};
        crate::models::install_runtimes(data_home,variant,&AtomicBool::new(false),|_,_|{})?;return Ok(Some(json!({"installed":variant,"verified":true})));
    }
    if args.iter().any(|s|s=="--list-devices"){return Ok(Some(json!(audio::devices()?)));}
    if let Some(seconds)=flag(args,"--capture-test"){
        let seconds:u64=seconds.parse()?;let stop=AtomicBool::new(false);let begin=Instant::now();let mut count=0u64;let mut peak=0f32;let mut statuses=Vec::new();
        let finish=AtomicBool::new(false);
        audio::capture(&cfg.audio,&stop,&finish,&||false,|chunk,_|{count+=chunk.len() as u64;peak=peak.max(chunk.iter().map(|v|v.abs()).fold(0.,f32::max));if begin.elapsed()>=Duration::from_secs(seconds){stop.store(true,std::sync::atomic::Ordering::Relaxed);}},|status|statuses.push(status.to_string()))?;
        return Ok(Some(json!({"capture_samples":count,"duration_s":begin.elapsed().as_secs_f64(),"peak_amplitude":peak,"device":statuses,"wasapi_native":true})));
    }
    if let Some(wav)=flag(args,"--replay"){
        // The whole live pipeline on a file with no sound and no window: capture, segmentation, recognition, translation.
        // Runs below normal priority so it can go on in the background.
        unsafe{let _=windows::Win32::System::Threading::SetPriorityClass(windows::Win32::System::Threading::GetCurrentProcess(),windows::Win32::System::Threading::BELOW_NORMAL_PRIORITY_CLASS);}
        let seconds=audio::read_wav(&PathBuf::from(wav))?.len() as f64/16000.;
        let speed:f64=flag(args,"--speed").unwrap_or("1").parse()?;
        unsafe{std::env::set_var("SONIVRA_REPLAY",wav);std::env::set_var("SONIVRA_REPLAY_SPEED",speed.to_string());}
        let engine=crate::engine::Engine::new();let begin=Instant::now();
        engine.send(crate::engine::Control::Start(cfg.clone()))?;
        let mut lines:Vec<Value>=Vec::new();let (mut id,mut fed)=(0u64,None::<Instant>);
        // Stability of the provisional text: how often it changes, and how often it rewrites characters already shown.
        let (mut shown,mut changes,mut rewrites)=(String::new(),0u32,0u32);
        loop{
            std::thread::sleep(Duration::from_millis(10));
            let s=engine.snapshot.lock().unwrap().clone();
            if matches!(s.phase,crate::pipeline::Phase::Failed){bail!("{}: {}",s.error_key,s.error);}
            if s.phase==crate::pipeline::Phase::Listening&&fed.is_none(){fed=Some(Instant::now());}
            let Some(start)=fed else{continue};let t=start.elapsed().as_secs_f64();
            let (translations,revisions)={let mut snap=engine.snapshot.lock().unwrap();(std::mem::take(&mut snap.translations),std::mem::take(&mut snap.revisions))};
            if s.interim!=shown{
                if !s.interim.is_empty()&&!shown.is_empty(){changes+=1;let keep:String=shown.chars().take(shown.chars().count().saturating_sub(2)).collect();if !s.interim.starts_with(&keep){rewrites+=1;}}
                shown=s.interim.clone();
            }
            if s.latest_id!=0&&(s.latest_id!=id||lines.last().is_none_or(|l|l["source"]!=s.source.as_str()||l["target"]!=s.target.as_str())){
                if s.latest_id!=id{id=s.latest_id;lines.push(json!({"id":id,"source":s.source,"target":s.target,"t_source_s":t,"t_target_s":t}));}
                else if let Some(l)=lines.last_mut(){l["source"]=json!(s.source);if l["target"]!=s.target.as_str(){l["t_target_s"]=json!(t);}l["target"]=json!(s.target);}
            }
            for (tid,_,target) in &translations{if let Some(line)=lines.iter_mut().find(|line|line["id"]==*tid){if line["target"]!=target.as_str(){line["t_target_s"]=json!(t);}line["target"]=json!(target);}}
            for (tid,_,target) in &revisions{if let Some(line)=lines.iter_mut().find(|line|line["id"]==*tid){line["target"]=json!(target);}}
            let settled=!s.translating&&s.backlog==0&&s.translation_backlog==0&&!s.asr_busy;
            // Queued sentences are kept, so the last translation can land after the file ends.
            let settle_limit=seconds/speed+6.+cfg.asr.timeout_s as f64+180.;
            if t>seconds/speed+6.&&(settled||t>settle_limit){break;}
        }
        engine.shutdown();
        let snapshot=engine.snapshot.lock().unwrap().clone();
        if snapshot.latest_id!=0&&(snapshot.latest_id!=id||lines.last().is_none_or(|l|l["source"]!=snapshot.source.as_str()||l["target"]!=snapshot.target.as_str())){
            if snapshot.latest_id!=id{lines.push(json!({"id":snapshot.latest_id,"source":snapshot.source,"target":snapshot.target}));}
            else if let Some(l)=lines.last_mut(){l["source"]=json!(snapshot.source);l["target"]=json!(snapshot.target);}
        }
        for (tid,_,target) in &snapshot.translations{if let Some(line)=lines.iter_mut().find(|line|line["id"]==*tid){line["target"]=json!(target);}}
        for (tid,_,target) in &snapshot.revisions{if let Some(line)=lines.iter_mut().find(|line|line["id"]==*tid){line["target"]=json!(target);}}
        let lat:Vec<f64>=snapshot.latencies.iter().copied().collect();
        return Ok(Some(json!({"audio_s":seconds,"speed":speed,"wall_s":begin.elapsed().as_secs_f64(),"lines":lines,"text":lines.iter().filter_map(|l|l["source"].as_str()).collect::<Vec<_>>().join("\n"),
            "after_speech_p50_ms":metrics::percentile(&lat,0.5),"after_speech_p95_ms":metrics::percentile(&lat,0.95),"dropped":snapshot.dropped,"interim_changes":changes,"interim_rewrites":rewrites,"error":snapshot.error})));
    }
    if let Some(wav)=flag(args,"--simulate"){
        // Replays a file through the live segmenter and recognizes each segment the way the live pipeline does.
        let audio=audio::read_wav(&PathBuf::from(wav))?;let stop=AtomicBool::new(false);
        let mut worker=Worker::start(&cfg.asr,&stop)?;let vocabulary=crate::config::Vocabulary::parse(&cfg.translation.glossary);
        let segments=file_segments(&audio,&cfg.audio);
        // Developer evidence: the exact segments, so another recognizer can be compared on the same audio.
        if let Some(dir)=flag(args,"--dump-segments"){
            std::fs::create_dir_all(dir)?;let spec=hound::WavSpec{channels:1,sample_rate:16000,bits_per_sample:16,sample_format:hound::SampleFormat::Int};
            for (i,a) in segments.iter().enumerate(){let mut w=hound::WavWriter::create(PathBuf::from(dir).join(format!("seg{i:03}.wav")),spec)?;for v in a{w.write_sample((v.clamp(-1.,1.)*32767.) as i16)?;}w.finalize()?;}
        }
        let (mut before,mut texts,mut times)=(String::new(),Vec::new(),Vec::new());
        for (i,a) in segments.iter().enumerate(){
            let begin=Instant::now();let text=vocabulary.fix(&worker.transcribe(i as u64+1,a,&cfg.asr,&vocabulary.terms,&before,&stop)?);
            times.push(begin.elapsed().as_secs_f64()*1000.);before=crate::worker::recent(&before,&text);texts.push(text);
        }
        return Ok(Some(json!({"segments":texts,"text":texts.join("\n"),"asr_p50_ms":metrics::percentile(&times,0.5),"asr_p95_ms":metrics::percentile(&times,0.95),"audio_s":audio.len() as f64/16000.})));
    }
    let wav=flag(args,"--transcribe").or_else(||flag(args,"--benchmark"));let text=flag(args,"--translate");
    if wav.is_none()&&text.is_none(){return Ok(None);}
    let split=flag(args,"--transcribe").is_some()&&flag(args,"--benchmark").is_none();
    let rounds:usize=flag(args,"--rounds").unwrap_or("1").parse()?;if !(1..=100).contains(&rounds){bail!("rounds must be 1..100");}
    let stop=Arc::new(AtomicBool::new(false));let gpu=metrics::Gpu::new();
    let started=Instant::now();let idle=metrics::sample(0,0,gpu.as_ref());let sampler=metrics::Sampler::start();
    let mut worker=if wav.is_some(){Some(Worker::start(&cfg.asr,&stop)?)}else{None};
    let rt=tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let translator=if cfg.translation.enabled{Some(rt.block_on(Translator::start(cfg.translation.clone(),&stop))?)}else{None};
    let cold_ms=started.elapsed().as_secs_f64()*1000.;
    let audio=if let Some(wav)=wav{Some(audio::read_wav(&PathBuf::from(wav))?)}else{None};
    let vocabulary=crate::config::Vocabulary::parse(&cfg.translation.glossary);
    let mut results=Vec::new();let mut history=VecDeque::new();let mut peak=metrics::sample(worker.as_ref().map_or(0,Worker::pid),translator.as_ref().map_or(0,Translator::pid),gpu.as_ref());
    for i in 0..rounds{
        let begin=Instant::now();
        let source=if let Some(worker)=&mut worker{
            let audio=audio.as_ref().unwrap();
            if split{
                let mut before=String::new();let mut lines=Vec::new();
                for (n,segment) in file_segments(audio,&cfg.audio).iter().enumerate(){
                    let text=vocabulary.fix(&worker.transcribe(((i*1000)+n+1) as u64,segment,&cfg.asr,&vocabulary.terms,&before,&stop)?);
                    if text.chars().any(char::is_alphanumeric){before=crate::worker::recent(&before,&text);lines.push(text);}
                }
                lines.join("\n")
            }else{worker.transcribe(i as u64+1,audio,&cfg.asr,&[],"",&stop)?}
        }else{text.context("No source text")?.into()};
        let asr_ms=begin.elapsed().as_secs_f64()*1000.;let duration=audio.as_ref().map_or(0.,|v|v.len() as f64/16000.);
        let mut translation=String::new();let mut first=0.;let translated=Instant::now();
        if let Some(translator)=&translator{
            let cancel=Cancellation{stop:stop.clone(),latest:Arc::new(AtomicU64::new(i as u64+1)),id:i as u64+1,hold:true};
            if split&&source.contains('\n'){
                let mut lines=Vec::new();
                for (n,line) in source.lines().enumerate(){
                    let id=((i*1000)+n+1) as u64;
                    let token=Cancellation{stop:stop.clone(),latest:Arc::new(AtomicU64::new(id)),id,hold:true};
                    let (target,ttft)=rt.block_on(translator.translate(line,&history,&token,|_,_|{}))?;
                    if first==0.{first=ttft;}
                    history.push_back((line.to_string(),target.clone()));while history.len()>cfg.translation.history_turns{history.pop_front();}
                    lines.push(target);
                }
                translation=lines.join("\n");
            }else{
                let (target,ttft)=rt.block_on(translator.translate(&source,&history,&cancel,|_,_|{}))?;translation=target;first=ttft;
                history.push_back((source.clone(),translation.clone()));while history.len()>cfg.translation.history_turns{history.pop_front();}
            }
        }
        let memory=metrics::sample(worker.as_ref().map_or(0,Worker::pid),translator.as_ref().map_or(0,Translator::pid),gpu.as_ref());
        peak.main_rss=peak.main_rss.max(memory.main_rss);peak.asr_rss=peak.asr_rss.max(memory.asr_rss);peak.translation_rss=peak.translation_rss.max(memory.translation_rss);peak.combined_rss=peak.combined_rss.max(memory.combined_rss);peak.gpu_device_used=peak.gpu_device_used.max(memory.gpu_device_used);
        results.push(json!({"source":source,"translation":translation,"audio_s":duration,"asr_ms":asr_ms,"asr_rtf":if duration>0.{Some(asr_ms/1000./duration)}else{None},"translation_ttft_ms":first,"translation_ms":translated.elapsed().as_secs_f64()*1000.,"file_processing_ms":begin.elapsed().as_secs_f64()*1000.,"memory":memory}));
    }
    let processing:Vec<f64>=results.iter().map(|v|v["file_processing_ms"].as_f64().unwrap()).collect();
    let sampled=sampler.finish();
    Ok(Some(json!({"schema":1,"cold_start_ms":cold_ms,"rounds":results,"processing_p50_ms":metrics::percentile(&processing,0.5),"processing_p95_ms":metrics::percentile(&processing,0.95),"idle":idle,"peak_sampled":peak,"continuous_sampling":sampled,"gpu_note":"NVML whole-device usage. WDDM per-process allocation unavailable. 20 ms sampled peaks may miss shorter transients.","end_to_end_live_latency":null,"latency_note":"File processing time excludes recording and VAD endpointing. Live latency is measured separately in the pipeline."})))
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn a_file_transcript_keeps_the_utterance(){
        let audio=audio::read_wav(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio/test/12677001980660723842.wav").as_path()).unwrap();
        let segments=file_segments(&audio,&crate::config::Audio::default());
        assert_eq!(segments.len(),1);
        assert!(segments[0].len()>16000*4);
    }
}
