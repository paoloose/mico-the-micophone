//! Applications on Windows: the processes with audio sessions on any output, grouped into the
//! apps the user knows, and captured with WASAPI process loopback (Windows 10 build 20348 and
//! later), which records a process and its children whatever output they play to.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use mico_backend::apps::AudioProcess;
use mico_backend::jitter::FeedProducer;
use windows::Win32::Foundation::{CloseHandle, HANDLE, S_OK};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, AudioSessionStateActive,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioClient, IAudioSessionControl2,
    IAudioSessionManager2, IMMDeviceEnumerator, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{HSTRING, Interface, PWSTR, implement};

use crate::plan::{Endpoint, Flow};
use crate::streams::{BUFFER_100NS, Event, Stream, capture_with, format};

/// A process with an audio session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionProcess {
    pub pid: u32,
    /// The top process of the same program (a browser's main process for its audio helper).
    pub root: u32,
    pub exe: PathBuf,
    pub app: String,
    pub playing: bool,
}

impl SessionProcess {
    /// As the shared app grouping sees it.
    pub fn audio_process(&self) -> AudioProcess {
        AudioProcess {
            object: self.pid,
            app: self.app.clone(),
            playing: self.playing,
        }
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: our own handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Every process's parent and file name, from a process snapshot.
fn process_table() -> HashMap<u32, (u32, String)> {
    let mut table = HashMap::new();
    // SAFETY: a process snapshot read with a properly sized entry, then closed.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return table;
        };
        let snap = Handle(snap);
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap.0, &mut e).is_ok();
        while ok {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase();
            table.insert(e.th32ProcessID, (e.th32ParentProcessID, name));
            ok = Process32NextW(snap.0, &mut e).is_ok();
        }
    }
    table
}

/// The top process of `pid`'s program: up through parents with the same file name.
pub fn root_of(pid: u32, table: &HashMap<u32, (u32, String)>) -> u32 {
    let mut cur = pid;
    for _ in 0..64 {
        let Some((parent, name)) = table.get(&cur) else {
            break;
        };
        match table.get(parent) {
            Some((_, pname)) if pname == name && *parent != cur => cur = *parent,
            _ => break,
        }
    }
    cur
}

fn exe_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: a query-only handle, closed after reading the path into a sized buffer.
    unsafe {
        let h = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(
            &buf[..len as usize],
        )))
    }
}

/// The name a program gives itself (its version resource's FileDescription: "Google Chrome",
/// "Spotify"), else its file name without `.exe`.
pub fn app_name(exe: &Path) -> String {
    description(exe)
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| {
            exe.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Unknown".into())
        })
}

fn description(exe: &Path) -> Option<String> {
    let file = HSTRING::from(exe.as_os_str());
    // SAFETY: the version block is read into a buffer of the size Windows asked for, and the
    // values VerQueryValueW points to lie inside it.
    unsafe {
        let size = GetFileVersionInfoSizeW(&file, None);
        if size == 0 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        GetFileVersionInfoW(&file, None, size, block.as_mut_ptr().cast()).ok()?;
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(
            block.as_ptr().cast(),
            &HSTRING::from(r"\VarFileInfo\Translation"),
            &mut p,
            &mut len,
        )
        .as_bool()
            || len < 4
        {
            return None;
        }
        let lang = *(p as *const u16);
        let codepage = *(p as *const u16).add(1);
        let key = format!(r"\StringFileInfo\{lang:04x}{codepage:04x}\FileDescription");
        if !VerQueryValueW(block.as_ptr().cast(), &HSTRING::from(key), &mut p, &mut len).as_bool()
            || len == 0
        {
            return None;
        }
        let s = std::slice::from_raw_parts(p as *const u16, len as usize);
        let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        Some(String::from_utf16_lossy(&s[..end]).trim().to_string())
    }
}

/// The processes with audio sessions on any output now (Mico itself and system sounds left
/// out). Names are cached by path.
pub fn processes(
    e: &IMMDeviceEnumerator,
    endpoints: &[Endpoint],
    names: &mut HashMap<PathBuf, String>,
) -> Vec<SessionProcess> {
    let own = std::process::id();
    let mut found: HashMap<u32, bool> = HashMap::new();
    // SAFETY: COM calls on live objects; every result is checked.
    unsafe {
        for endpoint in endpoints.iter().filter(|d| d.flow == Flow::Render) {
            let Ok(device) = e.GetDevice(&HSTRING::from(endpoint.id.as_str())) else {
                continue;
            };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                continue;
            };
            let Ok(sessions) = manager.GetSessionEnumerator() else {
                continue;
            };
            for k in 0..sessions.GetCount().unwrap_or(0) {
                let Some(s) = sessions
                    .GetSession(k)
                    .ok()
                    .and_then(|s| s.cast::<IAudioSessionControl2>().ok())
                else {
                    continue;
                };
                if s.IsSystemSoundsSession() == S_OK {
                    continue;
                }
                let pid = s.GetProcessId().unwrap_or(0);
                if pid == 0 || pid == own {
                    continue;
                }
                let playing = s.GetState().is_ok_and(|st| st == AudioSessionStateActive);
                *found.entry(pid).or_default() |= playing;
            }
        }
    }
    let table = process_table();
    let mut v: Vec<SessionProcess> = found
        .into_iter()
        .filter_map(|(pid, playing)| {
            let exe = exe_path(pid)?;
            let app = names
                .entry(exe.clone())
                .or_insert_with(|| app_name(&exe))
                .clone();
            Some(SessionProcess {
                pid,
                root: root_of(pid, &table),
                exe,
                app,
                playing,
            })
        })
        .filter(|p| !p.app.eq_ignore_ascii_case("mico") && !p.exe.ends_with("micod-wasapi.exe"))
        .collect();
    v.sort_by_key(|p| p.pid);
    v
}

/// Tells the waiting thread that an activation finished.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Mutex<Option<mpsc::Sender<()>>>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _operation: windows::core::Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        if let Some(tx) = self.0.lock().ok().and_then(|mut t| t.take()) {
            let _ = tx.send(());
        }
        Ok(())
    }
}

/// A `PROPVARIANT` holding a blob, laid out as Windows reads it (`VT_BLOB`).
#[repr(C)]
struct BlobVariant {
    vt: u16,
    reserved: [u16; 3],
    size: u32,
    data: *const u8,
}

const VT_BLOB: u16 = 65;

/// An audio client recording process `root` and its children.
fn loopback_client(root: u32) -> windows::core::Result<(IAudioClient, Event)> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: root,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let blob = BlobVariant {
        vt: VT_BLOB,
        reserved: [0; 3],
        size: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
        data: (&params as *const AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
    };
    const _: () = assert!(std::mem::size_of::<BlobVariant>() == std::mem::size_of::<PROPVARIANT>());
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(Mutex::new(Some(tx))).into();
    let fmt = format(2);
    // SAFETY: the parameters and the blob outlive the activation (it is waited for below); the
    // blob has PROPVARIANT's layout (checked at compile time); the client is initialised once.
    unsafe {
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some((&blob as *const BlobVariant).cast()),
            &handler,
        )?;
        if rx.recv_timeout(Duration::from_secs(5)).is_err() {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "process loopback activation timed out",
            ));
        }
        let mut hr = windows::core::HRESULT(0);
        let mut unknown = None;
        op.GetActivateResult(&mut hr, &mut unknown)?;
        hr.ok()?;
        let client: IAudioClient = unknown
            .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?
            .cast()?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            BUFFER_100NS,
            0,
            &fmt,
            None,
        )?;
        let event = Event::new()?;
        client.SetEventHandle(event.handle())?;
        Ok((client, event))
    }
}

/// Records application process tree `root` into `feed`.
pub fn capture(root: u32, feed: FeedProducer) -> Result<Stream, String> {
    capture_with(
        "mico-app",
        "application",
        move || loopback_client(root),
        2,
        feed,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_belong_to_their_top_process() {
        let t: HashMap<u32, (u32, String)> = [
            (1, (0, "explorer.exe".to_string())),
            (10, (1, "chrome.exe".into())),
            (11, (10, "chrome.exe".into())),
            (12, (11, "chrome.exe".into())),
            (20, (10, "notepad.exe".into())),
            (30, (99, "orphan.exe".into())),
        ]
        .into_iter()
        .collect();
        assert_eq!(root_of(12, &t), 10);
        assert_eq!(root_of(10, &t), 10);
        assert_eq!(root_of(20, &t), 20);
        assert_eq!(root_of(30, &t), 30);
        assert_eq!(root_of(77, &t), 77);
    }
}
