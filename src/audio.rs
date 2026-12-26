use anyhow::{Context,Result,bail};
use serde::Serialize;
use std::{collections::VecDeque,path::Path,sync::{Mutex,atomic::{AtomicBool,Ordering}},time::{Instant,Duration}};
use wasapi::*;
use crate::{config::Audio,pipeline::{Segment,Segmenter}};

#[derive(Clone,Debug,Serialize)]
pub struct AudioDevice {pub id:String,pub name:String,pub microphone:bool}
pub fn devices()->Result<Vec<AudioDevice>>{
    std::thread::spawn(||->Result<Vec<AudioDevice>>{
        initialize_mta().ok()?;
        let e=DeviceEnumerator::new()?;let mut out=Vec::new();
        for (direction,microphone) in [(Direction::Render,false),(Direction::Capture,true)]{
            let collection=e.get_device_collection(direction)?;
            for i in 0..collection.get_nbr_devices()?{let device=collection.get_device_at_index(i)?;out.push(AudioDevice{id:device.get_id()?,name:device.get_friendlyname()?,microphone});}
        }
        Ok(out)
    }).join().map_err(|_|anyhow::anyhow!("Audio enumeration thread failed"))?
}
/// Programs that have a window or an audio session, sorted and without duplicates.
pub fn app_names()->Vec<String>{
    std::thread::spawn(||{
        let _=initialize_mta();
        let procs:std::collections::HashMap<u32,String>=process_pids().into_iter().collect();
        let mut names=Vec::new();
        for pid in window_pids().into_iter().chain(session_pids()){
            if let Some(name)=procs.get(&pid){
                // Capturing Sonivra itself would only hear silence.
                if !name.eq_ignore_ascii_case("Sonivra.exe"){names.push(name.clone());}
            }
        }
        names.sort_by_key(|n|n.to_lowercase());
        names.dedup_by(|a,b|a.eq_ignore_ascii_case(b));
        names
    }).join().unwrap_or_default()
}
fn process_alive(pid:u32)->bool{
    use windows::Win32::{Foundation::{CloseHandle,ERROR_ACCESS_DENIED},System::Threading::{OpenProcess,PROCESS_QUERY_LIMITED_INFORMATION}};
    // Access denied means the process is running at a higher integrity level, not that it exited.
    unsafe{match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,false,pid){Ok(handle)=>{let _=CloseHandle(handle);true},Err(error)=>error.code()==ERROR_ACCESS_DENIED.to_hresult()}}
}
fn foreground_pid()->u32{
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow,GetWindowThreadProcessId};
    unsafe{let window=GetForegroundWindow();let mut pid=0u32;if !window.is_invalid(){GetWindowThreadProcessId(window,Some(&mut pid));}pid}
}
/// Prefer the matching program that currently has the foreground window, so two copies of one app do not pick the wrong sound.
/// The process list is used as well, so a program with no window title can still be captured.
fn pick_process(name:&str)->Option<u32>{
    let matches:Vec<u32>=process_pids().into_iter().filter(|(_,n)|n.eq_ignore_ascii_case(name)).map(|(pid,_)|pid).collect();
    let front=foreground_pid();
    if matches.contains(&front){return Some(front);}
    let windows=window_pids();
    matches.iter().copied().find(|pid|windows.contains(pid)).or_else(||matches.first().copied())
}
fn session_pids()->Vec<u32>{
    use windows::{core::Interface,Win32::{Media::Audio::{DEVICE_STATE_ACTIVE,IMMDeviceEnumerator,IAudioSessionControl2,IAudioSessionManager2,MMDeviceEnumerator,eRender},System::Com::{CLSCTX_ALL,CoCreateInstance}}};
    let mut found=Vec::new();
    unsafe{
        let Ok(enumerator)=CoCreateInstance::<_,IMMDeviceEnumerator>(&MMDeviceEnumerator,None,CLSCTX_ALL) else{return found};
        // A game can play to a headset or HDMI device that is not the Windows default.
        let Ok(devices)=enumerator.EnumAudioEndpoints(eRender,DEVICE_STATE_ACTIVE) else{return found};
        let Ok(count)=devices.GetCount() else{return found};
        for d in 0..count{
            let Ok(device)=devices.Item(d) else{continue};
            let Ok(manager)=device.Activate::<IAudioSessionManager2>(CLSCTX_ALL,None) else{continue};
            let Ok(sessions)=manager.GetSessionEnumerator() else{continue};
            let Ok(sessions_count)=sessions.GetCount() else{continue};
            for i in 0..sessions_count{
                let Ok(session)=sessions.GetSession(i as i32) else{continue};
                let Ok(control)=session.cast::<IAudioSessionControl2>() else{continue};
                if let Ok(pid)=control.GetProcessId(){if pid!=0{found.push(pid);}}
            }
        }
    }
    found
}
fn window_pids()->Vec<u32>{
    use windows::{Win32::{Foundation::*,UI::WindowsAndMessaging::*},core::BOOL};
    unsafe extern "system" fn each(window:HWND,out:LPARAM)->BOOL{unsafe{
        if IsWindowVisible(window).as_bool()&&GetWindow(window,GW_OWNER).is_err(){
            let mut pid=0u32;GetWindowThreadProcessId(window,Some(&mut pid));
            if pid!=0{(*(out.0 as *mut Vec<u32>)).push(pid);}
        }
        BOOL(1)
    }}
    let mut found=Vec::new();
    unsafe{let _=EnumWindows(Some(each),LPARAM(&mut found as *mut _ as isize));}
    found
}
fn process_pids()->Vec<(u32,String)>{
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot,Process32FirstW,Process32NextW,PROCESSENTRY32W,TH32CS_SNAPPROCESS};
    let mut found=Vec::new();
    unsafe{
        let Ok(snapshot)=CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS,0) else{return found};
        let mut entry=PROCESSENTRY32W{dwSize:std::mem::size_of::<PROCESSENTRY32W>() as u32,..Default::default()};
        if Process32FirstW(snapshot,&mut entry).is_ok(){
            loop{
                let len=entry.szExeFile.iter().position(|c|*c==0).unwrap_or(entry.szExeFile.len());
                let name=String::from_utf16_lossy(&entry.szExeFile[..len]);
                if entry.th32ProcessID!=0&&!name.is_empty(){found.push((entry.th32ProcessID,name));}
                if Process32NextW(snapshot,&mut entry).is_err(){break;}
            }
        }
        let _=windows::Win32::Foundation::CloseHandle(snapshot);
    }
    found
}
/// Feeds the default microphone into `queue` as 16 kHz mono until `stop` or `done`.
fn mic_into(queue:&Mutex<VecDeque<f32>>,stop:&AtomicBool,finish:&AtomicBool,done:&AtomicBool,device_id:&str)->Result<()>{
    initialize_mta().ok()?;
    let enumerator=DeviceEnumerator::new()?;
    let device=if device_id.is_empty(){enumerator.get_default_device(Direction::Capture)?}else{
        let device=enumerator.get_device(device_id)?;
        // An unplugged headset can stay listed for a moment. Opening it would mix silence instead of reconnecting.
        if device.get_state()?!=DeviceState::Active{bail!("Microphone disconnected; reconnecting");}
        device
    };
    let mut client=device.get_iaudioclient()?;
    let format=WaveFormat::new(32,32,SampleType::Float,16000,1,None);
    client.initialize_client(&format,Direction::Capture,StreamMode::EventsShared{autoconvert:true,buffer_duration_hns:200000},None)?;
    let event=client.set_get_eventhandle()?;let capture=client.get_audiocaptureclient()?;
    let mut bytes:VecDeque<u8>=VecDeque::new();
    client.start_stream()?;
    while !halted(stop,finish)&&!done.load(Ordering::Relaxed){
        let _=event.wait_for_event(100);
        while capture.get_next_packet_size()?.unwrap_or(0)>0{capture.read_from_device_to_deque(&mut bytes)?;}
        let mut q=queue.lock().unwrap();
        while bytes.len()>=4{let b=[bytes.pop_front().unwrap(),bytes.pop_front().unwrap(),bytes.pop_front().unwrap(),bytes.pop_front().unwrap()];q.push_back(f32::from_le_bytes(b));}
        // The two clocks drift; never let the microphone fall more than a second behind.
        while q.len()>16000{q.pop_front();}
    }
    client.stop_stream()?;Ok(())
}
/// Returns Ok(()) when `changed` reports a new device selection so the caller can reopen.
/// Test source: `SONIVRA_REPLAY=<wav>` feeds the file to the pipeline in real time (`SONIVRA_REPLAY_SPEED` scales the pace)
/// instead of capturing sound, so the whole live path can be exercised with no audio device and no sound played.
fn halted(stop:&AtomicBool,finish:&AtomicBool)->bool{stop.load(Ordering::Relaxed)||finish.load(Ordering::Relaxed)}
fn replay(path:&str,stop:&AtomicBool,finish:&AtomicBool,mut receive:impl FnMut(&[f32],Instant))->Result<()>{
    let mut audio=read_wav(Path::new(path))?;audio.extend(std::iter::repeat_n(0.,16000*3));
    let speed:f64=std::env::var("SONIVRA_REPLAY_SPEED").ok().and_then(|v|v.parse().ok()).unwrap_or(1.);
    let begin=Instant::now();
    for (i,chunk) in audio.chunks(320).enumerate(){
        let due=begin+Duration::from_secs_f64(i as f64*0.02/speed);
        while Instant::now()<due{if halted(stop,finish){return Ok(());}std::thread::sleep(Duration::from_millis(2));}
        if halted(stop,finish){return Ok(());}
        // Live capture always hands the segmenter a full 20 ms frame.
        if chunk.len()==320{receive(chunk,Instant::now());}
        else{let mut frame=chunk.to_vec();frame.resize(320,0.);receive(&frame,Instant::now());}
    }
    while !halted(stop,finish){std::thread::sleep(Duration::from_millis(50));}
    Ok(())
}
/// Splits a file the same way live capture does, so a long recording is not one recognition request.
pub fn file_segments(audio:&[f32],cfg:&Audio)->Vec<Segment>{
    let mut segmenter=Segmenter::new(cfg.clone());
    let mut gain=Gain::default();
    let start=Instant::now();
    let mut samples=0usize;
    let mut segments=Vec::new();
    for piece in audio.chunks(320){
        let mut chunk=piece.to_vec();
        if chunk.len()<320{chunk.resize(320,0.);}
        gain.apply(&mut chunk);
        samples+=320;
        if let Some(segment)=segmenter.feed(&chunk,start+Duration::from_secs_f64(samples as f64/16000.)){segments.push(segment);}
    }
    let tail=cfg.silence_ms.max(200) as usize*16;
    for _ in 0..tail.div_ceil(320){
        samples+=320;
        if let Some(segment)=segmenter.feed(&[0.;320],start+Duration::from_secs_f64(samples as f64/16000.)){segments.push(segment);}
    }
    if let Some(segment)=segmenter.flush(start+Duration::from_secs_f64(samples as f64/16000.)){segments.push(segment);}
    if segments.is_empty()&&!audio.is_empty(){
        // Quiet speech can miss the detector. Keep each request within the live length limit.
        let now=Instant::now();
        let limit=(cfg.max_segment_ms as usize*16).max(16000);
        for piece in audio.chunks(limit){segments.push(Segment{id:0,audio:piece.to_vec(),onset:now,ended:now,submitted:now});}
    }
    segments
}
pub fn capture(cfg:&Audio,stop:&AtomicBool,finish:&AtomicBool,changed:&dyn Fn()->bool,receive:impl FnMut(&[f32],Instant),report:impl FnMut(&str))->Result<()> {
    if let Ok(path)=std::env::var("SONIVRA_REPLAY"){return replay(&path,stop,finish,receive);}
    let mix=cfg.mix_mic&&!cfg.microphone;
    let queue=Mutex::new(VecDeque::new());let done=AtomicBool::new(false);let mic_error=Mutex::new(None::<String>);
    std::thread::scope(|scope|{
        if mix{scope.spawn(||{
            // A failed microphone must not leave the mix looking as if the voice is included.
            if let Err(error)=mic_into(&queue,stop,finish,&done,&cfg.mic_device){*mic_error.lock().unwrap()=Some(format!("Microphone mix failed: {error:#}"));}
        });}
        let result=capture_main(cfg,stop,finish,changed,receive,report,mix.then_some(&queue),mix.then_some(&mic_error));
        done.store(true,Ordering::Release);result
    })
}
fn capture_main(cfg:&Audio,stop:&AtomicBool,finish:&AtomicBool,changed:&dyn Fn()->bool,mut receive:impl FnMut(&[f32],Instant),mut report:impl FnMut(&str),mic:Option<&Mutex<VecDeque<f32>>>,mic_error:Option<&Mutex<Option<String>>>)->Result<()> {
    initialize_mta().ok()?;
    // Adds the microphone to a frame of the captured sound.
    let mut give=|frame:&mut [f32],at:Instant|{if let Some(mic)=mic{let mut q=mic.lock().unwrap();for s in frame.iter_mut(){if let Some(m)=q.pop_front(){*s=(*s+m).clamp(-1.,1.);}}}receive(frame,at);};
    let enumerator=DeviceEnumerator::new()?;
    let direction=if cfg.microphone{Direction::Capture}else{Direction::Render};
    // A leftover program selection must not replace the microphone the user just chose.
    let app=!cfg.microphone&&!cfg.process.is_empty();
    let mut app_pid=0u32;
    let (mut client,device_id)=if app{
        // One program's sound only (Windows process loopback), including the processes it started.
        let pid=pick_process(&cfg.process).with_context(||format!("{} is not running",cfg.process))?;
        app_pid=pid;
        report(&cfg.process);
        (AudioClient::new_application_loopback_client(pid,true)?,String::new())
    }else{
        let device=if cfg.device.is_empty(){enumerator.get_default_device(direction)?}else{
            let device=enumerator.get_device(&cfg.device)?;
            // An unplugged headset can stay listed for a moment. Opening it would capture silence instead of reconnecting.
            if device.get_state()?!=DeviceState::Active{bail!("Audio device disconnected; reconnecting");}
            device
        };
        let id=device.get_id()?;report(&device.get_friendlyname()?);
        (device.get_iaudioclient()?,id)
    };
    // WASAPI's shared-mode converter performs downmix and resampling once.
    let format=WaveFormat::new(32,32,SampleType::Float,16000,1,None);
    client.initialize_client(&format,Direction::Capture,StreamMode::EventsShared{autoconvert:true,buffer_duration_hns:200000},None)?;
    let event=client.set_get_eventhandle()?;
    let capture=client.get_audiocaptureclient()?;
    let mut queue:VecDeque<u8>=VecDeque::new();
    let mut frame=Vec::with_capacity(320);let mut checked=Instant::now();let mut last_packet=Instant::now();
    let mic_id=if mic.is_none(){String::new()}else if cfg.mic_device.is_empty(){enumerator.get_default_device(Direction::Capture).ok().and_then(|device|device.get_id().ok()).unwrap_or_default()}else{cfg.mic_device.clone()};
    client.start_stream()?;
    let result=(||->Result<()>{while !halted(stop,finish)&&!changed(){
        let _=event.wait_for_event(100);
        loop{
            if capture.get_next_packet_size()?.unwrap_or(0)==0{break;}
            capture.read_from_device_to_deque(&mut queue)?;
            last_packet=Instant::now();
            while queue.len()>=4{
                let sample=[queue.pop_front().unwrap(),queue.pop_front().unwrap(),queue.pop_front().unwrap(),queue.pop_front().unwrap()];
                frame.push(f32::from_le_bytes(sample));
                if frame.len()==320{give(&mut frame,Instant::now());frame.clear();}
            }
        }
        // Some loopback devices emit no packets during silence; advance VAD
        // with real elapsed silence so the final utterance is still flushed.
        if last_packet.elapsed()>=Duration::from_millis(100){let frames=(last_packet.elapsed().as_millis()/20).min(50);for _ in 0..frames{last_packet+=Duration::from_millis(20);give(&mut [0.;320],last_packet);}}
        if let Some(slot)=mic_error{if let Some(error)=slot.lock().unwrap().clone(){bail!("{error}");}}
        if checked.elapsed()>=Duration::from_secs(2){
            checked=Instant::now();
            if !app&&cfg.device.is_empty()&&enumerator.get_default_device(direction)?.get_id()?!=device_id{bail!("Default audio device changed; reconnecting");}
            // A chosen device can disappear without the capture call failing immediately.
            if !app&&!cfg.device.is_empty()&&!enumerator.get_device(&cfg.device).is_ok_and(|device|device.get_state().is_ok_and(|state|state==DeviceState::Active)){bail!("Audio device disconnected; reconnecting");}
            if mic.is_some()&&cfg.mic_device.is_empty()&&!mic_id.is_empty()&&enumerator.get_default_device(Direction::Capture)?.get_id()?!=mic_id{bail!("Default microphone changed; reconnecting");}
            if mic.is_some()&&!cfg.mic_device.is_empty()&&!enumerator.get_device(&cfg.mic_device).is_ok_and(|device|device.get_state().is_ok_and(|state|state==DeviceState::Active)){bail!("Microphone disconnected; reconnecting");}
            // A restarted program gets a new process id, so the old loopback must be reopened.
            if app&&!process_alive(app_pid){bail!("{} closed; reconnecting",cfg.process);}
        }
    }Ok(())})();
    let stopped=client.stop_stream();result?;stopped?;Ok(())
}
pub fn read_wav(path:&Path)->Result<Vec<f32>>{
    let wav=path.extension().and_then(|ext|ext.to_str()).is_some_and(|ext|ext.eq_ignore_ascii_case("wav"));
    if wav{
        match read_pcm_wav(path){
            Ok(audio)=>Ok(audio),
            // Some WAV files use a codec Windows can still decode.
            Err(wav_error)=>read_media(path).with_context(||format!("{wav_error:#}")),
        }
    }else{
        // Windows can already decode the common files people actually have, such as MP3 and M4A.
        read_media(path)
    }
}
fn read_pcm_wav(path:&Path)->Result<Vec<f32>>{
    let mut reader=hound::WavReader::open(path).context("Open PCM/float WAV audio")?;
    let spec=reader.spec();
    if spec.channels==0||spec.sample_rate==0||reader.duration()>600*spec.sample_rate{bail!("Use an audio sample of at most 600 seconds");}
    let raw:Vec<f32>=match spec.sample_format{hound::SampleFormat::Float=>reader.samples::<f32>().collect::<std::result::Result<Vec<_>,_>>()?,hound::SampleFormat::Int=>{let scale=2f32.powi(spec.bits_per_sample as i32-1);reader.samples::<i32>().map(|s|s.map(|v|v as f32/scale)).collect::<std::result::Result<Vec<_>,_>>()?}};
    finish_audio(raw,spec.channels,spec.sample_rate)
}
fn finish_audio(raw:Vec<f32>,channels:u16,sample_rate:u32)->Result<Vec<f32>>{
    if channels==0||sample_rate==0{bail!("The audio file has no usable format");}
    if raw.len() as u64>600*sample_rate as u64*channels as u64{bail!("Use an audio sample of at most 600 seconds");}
    let mono:Vec<f32>=raw.chunks_exact(channels as usize).map(|f|f.iter().sum::<f32>()/channels as f32).collect();
    if sample_rate==16000{return Ok(mono);}
    if mono.is_empty(){return Ok(Vec::new());}
    let count=(mono.len() as u64*16000/sample_rate as u64) as usize;
    Ok((0..count).map(|i|{let p=i as f64*sample_rate as f64/16000.;let n=p as usize;let f=(p-n as f64) as f32;mono[n]*(1.-f)+mono[(n+1).min(mono.len()-1)]*f}).collect())
}
fn media_path(path:&Path)->String{
    let path=std::fs::canonicalize(path).unwrap_or_else(|_|path.to_path_buf());
    let text=path.to_string_lossy();
    if let Some(rest)=text.strip_prefix(r"\\?\UNC\"){format!(r"\\{rest}")}
    else if let Some(rest)=text.strip_prefix(r"\\?\"){rest.to_string()}
    else{text.into_owned()}
}
fn read_media(path:&Path)->Result<Vec<f32>>{
    use windows::{core::HSTRING,Win32::{Media::MediaFoundation::*,System::Com::{COINIT_MULTITHREADED,CoInitializeEx,CoUninitialize}}};
    let text=media_path(path);
    unsafe{
        struct Com(bool);
        impl Drop for Com{fn drop(&mut self){if self.0{unsafe{CoUninitialize();}}}}
        let _com=Com(CoInitializeEx(None,COINIT_MULTITHREADED).is_ok());
        MFStartup(MF_VERSION,MFSTARTUP_FULL).context("Start Windows audio decoding")?;
        struct Mf;
        impl Drop for Mf{fn drop(&mut self){unsafe{let _=MFShutdown();}}}
        let _mf=Mf;
        let reader=MFCreateSourceReaderFromURL(&HSTRING::from(text),None).context("Open the audio file")?;
        let stream=MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        let kind=MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE,&MFMediaType_Audio)?;
        kind.SetGUID(&MF_MT_SUBTYPE,&MFAudioFormat_Float)?;
        reader.SetCurrentMediaType(stream,None,&kind).context("This file is not an audio format Windows can decode")?;
        let format=|reader:&IMFSourceReader|->Result<(u16,u32)>{
            let current=reader.GetCurrentMediaType(stream)?;
            let channels=current.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as u16;
            let sample_rate=current.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
            if channels==0||sample_rate==0{bail!("The audio file has no usable format");}
            Ok((channels,sample_rate))
        };
        let (mut channels,mut sample_rate)=format(&reader)?;
        let mut limit=600*sample_rate as usize*channels as usize;
        let mut raw=Vec::new();
        loop{
            let mut flags=0u32;let mut sample=None;
            reader.ReadSample(stream,0,None,Some(&mut flags),None,Some(&mut sample))?;
            if flags&MF_SOURCE_READERF_ERROR.0 as u32!=0{bail!("Windows could not decode this audio file");}
            if flags&MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32!=0{
                if !raw.is_empty(){bail!("The audio format changed while the file was being read");}
                (channels,sample_rate)=format(&reader)?;
                limit=600*sample_rate as usize*channels as usize;
            }
            if flags&MF_SOURCE_READERF_ENDOFSTREAM.0 as u32!=0{break;}
            let Some(sample)=sample else{continue};
            let buffer=sample.ConvertToContiguousBuffer()?;
            let mut data=std::ptr::null_mut();let mut len=0u32;
            buffer.Lock(&mut data,None,Some(&mut len))?;
            let copied=(||{
                let count=(len as usize)/4;
                let decoded=std::slice::from_raw_parts(data as *const f32,count);
                let room=limit.saturating_sub(raw.len());
                raw.extend_from_slice(&decoded[..count.min(room)]);
                Ok::<_,anyhow::Error>(())
            })();
            buffer.Unlock()?;
            copied?;
            if raw.len()>=limit{bail!("Use an audio sample of at most 600 seconds");}
        }
        if raw.is_empty(){bail!("The audio file has no sound");}
        finish_audio(raw,channels,sample_rate)
    }
}
/// Lifts quiet speech toward a usable level. Loud audio is unchanged, and near-silence is not amplified.
#[derive(Default)]
pub struct Gain { peak: f32 }
impl Gain {
    pub fn apply(&mut self, chunk: &mut [f32]) {
        if chunk.is_empty() { return; }
        let local = chunk.iter().fold(0.0f32, |a, v| a.max(v.abs()));
        self.peak = if local >= self.peak { local } else { self.peak * 0.985 + local * 0.015 };
        let gain = if (0.001..0.045).contains(&self.peak) { (0.09 / self.peak).clamp(1.0, 12.0) } else { 1.0 };
        if gain > 1.001 { for sample in chunk { *sample = (*sample * gain).clamp(-1.0, 1.0); } }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Audio, pipeline::Segmenter};
    use std::time::Instant;
    #[test]
    fn app_list_can_be_read() {
        let _=app_names();
    }
    #[test]
    fn process_list_includes_this_program() {
        let exe=std::env::current_exe().unwrap();
        let name=exe.file_name().unwrap().to_string_lossy();
        assert!(process_pids().iter().any(|(_,found)|found.eq_ignore_ascii_case(&name)));
        assert_eq!(pick_process(&name).is_some(),true);
    }
    #[test]
    fn quiet_speech_is_lifted_and_silence_is_not() {
        let mut gain = Gain::default();
        let mut speech = vec![0.002f32; 320];
        gain.apply(&mut speech);
        let speech_rms = (speech.iter().map(|v| v * v).sum::<f32>() / speech.len() as f32).sqrt();
        assert!(speech_rms > 0.003, "quiet speech should rise above the default threshold, got {speech_rms}");
        let mut silence = Gain::default();
        let mut quiet = vec![0.00005f32; 320];
        silence.apply(&mut quiet);
        assert!(quiet.iter().all(|v| v.abs() <= 0.00005 + f32::EPSILON), "near-silence must stay near silence");
    }
    #[test]
    fn quiet_fleurs_sample_keeps_the_utterance() {
        let audio = read_wav(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio/test/12677001980660723842.wav").as_path()).unwrap();
        let mut gain = Gain::default();
        let mut segmenter = Segmenter::new(Audio::default());
        let now = Instant::now();
        let mut kept = 0usize;
        for chunk in audio.chunks(320) {
            let mut buf = chunk.to_vec();
            gain.apply(&mut buf);
            if let Some(segment) = segmenter.feed(&buf, now) { kept += segment.audio.len(); }
        }
        if let Some(segment) = segmenter.flush(now) { kept += segment.audio.len(); }
        assert!(kept > 16000 * 4, "default detection should keep most of the 6.36 s sample, kept {kept} samples");
        let mut gain = Gain::default();
        let mut segmenter = Segmenter::new(Audio::default());
        let mut segments = 0usize;
        for chunk in audio.chunks(320) {
            let mut buf = chunk.to_vec();
            gain.apply(&mut buf);
            if segmenter.feed(&buf, now).is_some() { segments += 1; }
        }
        if segmenter.flush(now).is_some() { segments += 1; }
        assert_eq!(segments, 1, "the sample is one sentence and should not be split");
    }
    #[test]
    fn a_file_is_split_on_the_same_pause_as_live_capture() {
        let mut audio = vec![0.0f32; 1600];
        audio.extend(vec![0.02f32; 16000]);
        audio.extend(vec![0.0f32; 16000]);
        audio.extend(vec![0.02f32; 16000]);
        audio.push(0.02);
        let segments = file_segments(&audio, &Audio::default());
        assert_eq!(segments.len(), 2, "a pause between two phrases should become two recognition requests");
        assert!(segments.iter().all(|segment| segment.audio.len() >= 320));
    }
    #[test]
    fn quiet_file_fallback_stays_within_the_segment_limit() {
        let audio = vec![0.0f32; 16000 * 20];
        let segments = file_segments(&audio, &Audio::default());
        assert!(segments.len() > 1, "a long quiet file must not become one recognition request");
        assert!(segments.iter().all(|segment| segment.audio.len() <= 8000 * 16));
    }
    #[test]
    fn a_broken_audio_file_is_rejected() {
        let path = std::env::temp_dir().join(format!("sonivra-bad-audio-{}.mp3", std::process::id()));
        std::fs::write(&path, b"not audio").unwrap();
        let error = format!("{:#}", read_wav(&path).unwrap_err());
        assert!(!error.contains("PCM/float WAV"), "a non-WAV file should not fail as a WAV: {error}");
        let _ = std::fs::remove_file(path);
    }
    #[test]
    fn windows_decodes_common_audio_files() {
        let wav = read_wav(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio/test/12677001980660723842.wav").as_path()).unwrap();
        for name in ["sample.mp3", "sample.m4a", "sample.flac"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio/decode").join(name);
            let audio = read_wav(&path).unwrap_or_else(|error| panic!("{name}: {error:#}"));
            let delta = audio.len().abs_diff(wav.len());
            assert!(delta < 16000, "{name} length {} differs from the WAV length {}", audio.len(), wav.len());
            let peak = audio.iter().fold(0.0f32, |best, value| best.max(value.abs()));
            assert!(peak > 0.001, "{name} decoded near silence, peak {peak}");
        }
    }
}
