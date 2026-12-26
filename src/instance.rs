//! One GUI per data folder. A second launch wakes the copy that is already running.
use anyhow::{Context,Result};
use std::{path::Path,sync::atomic::{AtomicBool,Ordering},thread,time::Duration};
use windows::{Win32::{Foundation::{CloseHandle,ERROR_ALREADY_EXISTS,WAIT_OBJECT_0},System::Threading::{CreateEventW,CreateMutexW,INFINITE,OpenEventW,SetEvent,WaitForSingleObject,EVENT_MODIFY_STATE,SYNCHRONIZATION_SYNCHRONIZE}},core::HSTRING};

static WAKE:AtomicBool=AtomicBool::new(false);

fn key(home:&Path,kind:&str)->HSTRING{
    let mut hash=0xcbf29ce484222325u64;
    for b in home.to_string_lossy().to_lowercase().bytes(){hash^=u64::from(b);hash=hash.wrapping_mul(0x100000001b3);}
    HSTRING::from(format!("Local\\Sonivra-{kind}-{hash:x}"))
}

/// Returns false when another Sonivra already owns this data folder. That copy is asked to show its settings.
pub fn claim(home:&Path)->Result<bool>{
    let mutex=key(home,"mutex");
    let event=key(home,"show");
    unsafe{
        let handle=CreateMutexW(None,false,&mutex).context("Create the Sonivra instance lock")?;
        if windows::Win32::Foundation::GetLastError()==ERROR_ALREADY_EXISTS{
            let _=CloseHandle(handle);
            for _ in 0..40{
                if let Ok(signal)=OpenEventW(EVENT_MODIFY_STATE,false,&event){let _=SetEvent(signal);let _=CloseHandle(signal);break;}
                thread::sleep(Duration::from_millis(50));
            }
            return Ok(false);
        }
        // HANDLE is Copy and is not closed on drop. The OS releases the mutex when the process exits.
        let _=handle;
        let signal=CreateEventW(None,false,false,&event).context("Create the Sonivra wake event")?;
        let _=signal;
        let event_name=event.to_string();
        thread::spawn(move||{
            let name=HSTRING::from(event_name);
            let Ok(signal)=OpenEventW(SYNCHRONIZATION_SYNCHRONIZE,false,&name)else{return};
            loop{
                if WaitForSingleObject(signal,INFINITE)==WAIT_OBJECT_0{WAKE.store(true,Ordering::Release);}
            }
        });
        Ok(true)
    }
}

pub fn take_wake()->bool{WAKE.swap(false,Ordering::AcqRel)}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn a_second_claim_does_not_take_the_same_folder(){
        let home=std::env::temp_dir().join(format!("sonivra-instance-{}",std::process::id()));
        assert!(claim(&home).unwrap());
        assert!(!claim(&home).unwrap());
        let began=std::time::Instant::now();
        while !take_wake(){
            assert!(began.elapsed()<Duration::from_secs(2),"the running copy was not asked to show its settings");
            thread::sleep(Duration::from_millis(20));
        }
    }
}
