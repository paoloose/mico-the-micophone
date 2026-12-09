//! Only to Mico on Windows: an app's output moves to Mico App Sink (a speaker that plays
//! nothing), so it leaves the user's speakers while process loopback still brings it into Mico.
//!
//! The move uses Windows' per-app output setting (Settings ▸ Sound ▸ Volume mixer), through
//! the audio policy interface Windows' own settings use. It is not documented, but has kept
//! its shape since Windows 10 1803 (EarTrumpet relies on it). Windows remembers the setting
//! per app, so what an app had before is recorded in a file and put back when Only to Mico is
//! turned off, the source goes, or (after a crash) the next daemon sees the app.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Media::Audio::{EDataFlow, ERole, eConsole, eMultimedia, eRender};
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::core::{GUID, HRESULT, HSTRING, IInspectable, Interface};

/// The interface's id since Windows 10 21H2, and before.
const IIDS: [GUID; 2] = [
    GUID::from_u128(0xab3d4648_e242_459f_b02f_541c70306324),
    GUID::from_u128(0x2a59116d_6c4f_45e0_a74f_707e3fef9258),
];
/// Slots after IInspectable's six: 19 unused methods, then Set and Get.
const SET_SLOT: usize = 25;
const GET_SLOT: usize = 26;

type SetFn = unsafe extern "system" fn(*mut c_void, u32, EDataFlow, ERole, *mut c_void) -> HRESULT;
type GetFn =
    unsafe extern "system" fn(*mut c_void, u32, EDataFlow, ERole, *mut *mut c_void) -> HRESULT;

/// Render endpoint ids as the policy interface names them.
fn interface_id(endpoint: &str) -> String {
    format!(r"\\?\SWD#MMDEVAPI#{endpoint}#{{e6327cad-dcec-4949-ae8a-991e976a79d2}}")
}

/// The endpoint id inside an interface id (the inverse of [`interface_id`]).
fn endpoint_of(interface: &str) -> Option<String> {
    let rest = interface.strip_prefix(r"\\?\SWD#MMDEVAPI#")?;
    Some(rest.split('#').next()?.to_string())
}

/// The policy interface (a raw pointer: it has no public definition).
pub struct Policy {
    this: *mut c_void,
}

// SAFETY: the factory is agile (a WinRT activation factory); it is only used from the
// backend thread anyway.
unsafe impl Send for Policy {}

impl Policy {
    pub fn open() -> Option<Policy> {
        // SAFETY: activation of Windows' own class; the interface is asked for by id and its
        // reference is released on drop.
        unsafe {
            let factory: IInspectable =
                RoGetActivationFactory(&HSTRING::from("Windows.Media.Internal.AudioPolicyConfig"))
                    .ok()?;
            for iid in IIDS {
                let mut this = std::ptr::null_mut();
                if factory.query(&iid, &mut this).is_ok() && !this.is_null() {
                    return Some(Policy { this });
                }
            }
            None
        }
    }

    fn slot<T: Copy>(&self, n: usize) -> T {
        // SAFETY: `this` points at a COM object whose vtable has these slots (see SET_SLOT).
        unsafe {
            let vtable = *(self.this as *const *const usize);
            std::mem::transmute_copy(&*vtable.add(n))
        }
    }

    /// Where process `pid`'s app plays (an endpoint id), when it has its own setting.
    pub fn get(&self, pid: u32) -> Option<String> {
        let get: GetFn = self.slot(GET_SLOT);
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's own signature; the returned HSTRING is taken over and freed.
        unsafe {
            get(self.this, pid, eRender, eMultimedia, &mut out)
                .ok()
                .ok()?;
            if out.is_null() {
                return None;
            }
            let s: HSTRING = std::mem::transmute(out);
            endpoint_of(&s.to_string_lossy())
        }
    }

    /// Sends process `pid`'s app to endpoint `id`, or back to the default output (None).
    pub fn set(&self, pid: u32, endpoint: Option<&str>) -> windows::core::Result<()> {
        let set: SetFn = self.slot(SET_SLOT);
        let id = endpoint.map(|e| HSTRING::from(interface_id(e)));
        // the HSTRING handle itself, by value (as_ptr would be its characters); none: back to
        // the default output
        let raw = id.as_ref().map_or(std::ptr::null_mut(), |h| {
            // SAFETY: an HSTRING is one pointer-sized handle; it stays owned by `id`.
            unsafe { std::mem::transmute_copy::<HSTRING, *mut c_void>(h) }
        });
        for role in [eMultimedia, eConsole] {
            // SAFETY: the method's own signature; the HSTRING outlives the call.
            unsafe { set(self.this, pid, eRender, role, raw).ok()? };
        }
        Ok(())
    }
}

impl Drop for Policy {
    fn drop(&mut self) {
        // SAFETY: releases the reference `open` got.
        unsafe { drop(windows::core::IUnknown::from_raw(self.this)) };
    }
}

/// Apps Mico moved, and where they played before (empty: the default output), kept in a file
/// so a daemon that did not end cleanly is undone by the next one.
#[derive(Debug, Default)]
pub struct Ledger {
    path: Option<PathBuf>,
    moved: BTreeMap<PathBuf, String>,
}

impl Ledger {
    pub fn load(path: PathBuf) -> Ledger {
        let moved = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (exe, before) = l.split_once('\t')?;
                Some((PathBuf::from(exe), before.to_string()))
            })
            .collect();
        Ledger {
            path: Some(path),
            moved,
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let text: String = self
            .moved
            .iter()
            .map(|(exe, before)| format!("{}\t{before}\n", exe.display()))
            .collect();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(path, text) {
            tracing::warn!(error = %e, "cannot record the apps Mico moved");
        }
    }

    pub fn contains(&self, exe: &Path) -> bool {
        self.moved.contains_key(exe)
    }

    /// Records that `exe` was moved, and where it played before (once: a second move keeps
    /// the first "before").
    pub fn moved(&mut self, exe: &Path, before: Option<String>) {
        if !self.moved.contains_key(exe) {
            self.moved
                .insert(exe.to_path_buf(), before.unwrap_or_default());
            self.save();
        }
    }

    /// Where `exe` played before, forgetting it (None when Mico never moved it; Some(None):
    /// back to the default output).
    pub fn restore(&mut self, exe: &Path) -> Option<Option<String>> {
        let before = self.moved.remove(exe)?;
        self.save();
        Some((!before.is_empty()).then_some(before))
    }

    pub fn moved_apps(&self) -> impl Iterator<Item = &Path> {
        self.moved.keys().map(PathBuf::as_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_ids_round_trip() {
        let e = "{0.0.0.00000000}.{0b8b0d1a-1111-2222-3333-444455556666}";
        assert_eq!(endpoint_of(&interface_id(e)).as_deref(), Some(e));
        assert_eq!(endpoint_of("nonsense"), None);
    }

    #[test]
    fn the_ledger_survives_a_restart_and_keeps_the_first_before() {
        let d = std::env::temp_dir().join(format!("mico-ledger-{}", std::process::id()));
        let path = d.join("moved.tsv");
        let chrome = Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe");
        let mut l = Ledger::load(path.clone());
        l.moved(chrome, Some("{headset}".into()));
        l.moved(chrome, Some("{mico-sink}".into()));
        let mut again = Ledger::load(path.clone());
        assert!(again.contains(chrome));
        assert_eq!(again.restore(chrome), Some(Some("{headset}".into())));
        assert_eq!(again.restore(chrome), None);
        assert!(!Ledger::load(path).contains(chrome));
        let _ = std::fs::remove_dir_all(d);
    }
}
