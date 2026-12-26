//! Opens this copy of Sonivra when the user signs in to Windows.
use anyhow::{Context,Result,bail};
use std::path::Path;
use windows::{core::{HSTRING,w},Win32::System::Registry::{HKEY,HKEY_CURRENT_USER,KEY_SET_VALUE,REG_SZ,RegCloseKey,RegDeleteValueW,RegOpenKeyExW,RegSetValueExW}};

fn value_name(home:&Path)->String{
    if home==sonivra_default_home(){"Sonivra".into()}
    else{
        let mut hash=0xcbf29ce484222325u64;
        for b in home.to_string_lossy().to_lowercase().bytes(){hash^=u64::from(b);hash=hash.wrapping_mul(0x100000001b3);}
        format!("Sonivra-{hash:x}")
    }
}
fn sonivra_default_home()->std::path::PathBuf{
    sonivra::config::default_path().parent().map(Path::to_path_buf).unwrap_or_else(||std::path::PathBuf::from("."))
}
/// Command written to the current user's Run key. Paths are quoted so spaces stay intact.
pub fn command(exe:&Path,home:&Path,config:&Path)->String{
    let mut command=format!("\"{}\"",exe.display());
    let portable=exe.parent().is_some_and(|dir|dir.join("portable").is_file()&&dir==home);
    if home!=sonivra_default_home()&&!portable{command.push_str(&format!(" --home \"{}\"",home.display()));}
    if config!=home.join("config.toml"){command.push_str(&format!(" --config \"{}\"",config.display()));}
    command
}
fn open_run()->Result<HKEY>{
    let mut key=HKEY::default();
    let status=unsafe{RegOpenKeyExW(HKEY_CURRENT_USER,w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),Some(0),KEY_SET_VALUE,&mut key)};
    if status.is_err(){bail!("Cannot open the Windows startup list");}
    Ok(key)
}
/// Adds or removes the sign-in entry for this data folder.
pub fn apply(enabled:bool,home:&Path,config:&Path)->Result<()>{
    let key=open_run()?;
    let name=HSTRING::from(value_name(home));
    let result=(||{
        if enabled{
            let exe=std::env::current_exe().context("Find Sonivra.exe")?;
            let mut wide:Vec<u16>=command(&exe,home,config).encode_utf16().chain(std::iter::once(0)).collect();
            let bytes=unsafe{std::slice::from_raw_parts(wide.as_mut_ptr().cast::<u8>(),wide.len()*2)};
            let status=unsafe{RegSetValueExW(key,&name,Some(0),REG_SZ,Some(bytes))};
            if status.is_err(){bail!("Cannot write the Windows startup entry");}
        }else{
            let status=unsafe{RegDeleteValueW(key,&name)};
            // 2 is ERROR_FILE_NOT_FOUND: the entry was already absent.
            if status.is_err()&&status.0!=2{bail!("Cannot remove the Windows startup entry");}
        }
        Ok(())
    })();
    let _=unsafe{RegCloseKey(key)};
    result
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::path::PathBuf;
    #[test]
    fn startup_command_keeps_a_custom_folder(){
        let exe=PathBuf::from(r"C:\Apps\Sonivra.exe");
        let home=PathBuf::from(r"D:\Captions Home");
        let config=home.join("config.toml");
        assert_eq!(command(&exe,&home,&config),r#""C:\Apps\Sonivra.exe" --home "D:\Captions Home""#);
        let other=home.join("other.toml");
        assert!(command(&exe,&home,&other).contains(r#"--config "D:\Captions Home\other.toml""#));
    }
}
