//! Only to Mico on Windows: an app's output moves to Mico App Sink (a speaker that plays
//! nothing), so it leaves the user's speakers while process loopback still brings it into Mico.
//!
//! The move uses Windows' per-app output setting (Settings ▸ Sound ▸ Volume mixer), through
//! the audio policy interface Windows' own settings use. It is not documented, but has kept
//! its shape since Windows 10 1803 (EarTrumpet relies on it). Windows remembers the setting
//! per app, so what an app had before is recorded in a file and put back when Only to Mico is
//! turned off, the source goes, or (after a crash) the next daemon sees the app.

use std::ffi::c_void;
use std::io;

use windows::Win32::Foundation::{E_INVALIDARG, ERROR_NOT_FOUND};
use windows::Win32::Media::Audio::{EDataFlow, ERole, eConsole, eMultimedia, eRender};
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::core::{GUID, HRESULT, HSTRING, IInspectable, Interface};

use crate::ledger::OutputOverrides;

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

    fn get_role(&self, pid: u32, role: ERole) -> windows::core::Result<Option<String>> {
        let get: GetFn = self.slot(GET_SLOT);
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's own signature; the returned HSTRING is taken over and freed.
        unsafe {
            let result = get(self.this, pid, eRender, role, &mut out);
            if result == HRESULT::from_win32(ERROR_NOT_FOUND.0) {
                return Ok(None);
            }
            result.ok()?;
            let s: HSTRING = std::mem::transmute(out);
            if s.is_empty() {
                return Ok(None);
            }
            endpoint_of(&s.to_string_lossy())
                .map(Some)
                .ok_or_else(|| windows::core::Error::new(E_INVALIDARG, "invalid render endpoint"))
        }
    }

    pub fn get(&self, pid: u32) -> windows::core::Result<OutputOverrides> {
        Ok(OutputOverrides {
            multimedia: self.get_role(pid, eMultimedia)?,
            console: self.get_role(pid, eConsole)?,
        })
    }

    fn set_role(&self, pid: u32, role: ERole, endpoint: Option<&str>) -> windows::core::Result<()> {
        let set: SetFn = self.slot(SET_SLOT);
        let id = endpoint.map(|e| HSTRING::from(interface_id(e)));
        // the HSTRING handle itself, by value (as_ptr would be its characters); none: back to
        // the default output
        let raw = id.as_ref().map_or(std::ptr::null_mut(), |h| {
            // SAFETY: an HSTRING is one pointer-sized handle; it stays owned by `id`.
            unsafe { std::mem::transmute_copy::<HSTRING, *mut c_void>(h) }
        });
        // SAFETY: the method's own signature; the HSTRING outlives the call.
        unsafe { set(self.this, pid, eRender, role, raw).ok() }
    }

    pub fn set(&self, pid: u32, outputs: &OutputOverrides) -> io::Result<()> {
        let multimedia = self.set_role(pid, eMultimedia, outputs.multimedia.as_deref());
        let console = self.set_role(pid, eConsole, outputs.console.as_deref());
        multimedia.and(console).map_err(io::Error::other)
    }
}

impl Drop for Policy {
    fn drop(&mut self) {
        // SAFETY: releases the reference `open` got.
        unsafe { drop(windows::core::IUnknown::from_raw(self.this)) };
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
}
