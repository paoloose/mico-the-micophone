//! Reads the active audio endpoints, the defaults, and how many apps record Mico Mic.

use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
};
use windows::Win32::Devices::Properties::DEVPKEY_Device_EnumeratorName;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2,
    IMMDevice, IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator, eAll, eCapture, eConsole,
    eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::{HSTRING, Interface};

use crate::plan::{Endpoint, Flow, Snapshot};

/// The endpoint enumerator (one per backend thread; COM must be up).
pub fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    // SAFETY: COM is initialised on this thread by the caller.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn id_of(d: &IMMDevice) -> Option<String> {
    // SAFETY: GetId allocates the string with CoTaskMemAlloc; it is copied, then freed.
    unsafe {
        let p = d.GetId().ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn property(d: &IMMDevice, key: &PROPERTYKEY) -> String {
    // SAFETY: reading one property of a live device.
    unsafe {
        d.OpenPropertyStore(STGM_READ)
            .and_then(|s| s.GetValue(key))
            .map(|v| v.to_string())
            .unwrap_or_default()
    }
}

fn endpoint(d: &IMMDevice) -> Option<Endpoint> {
    let flow = match d.cast::<IMMEndpoint>().ok().and_then(|e| {
        // SAFETY: a live endpoint.
        unsafe { e.GetDataFlow() }.ok()
    })? {
        f if f == eCapture => Flow::Capture,
        f if f == eRender => Flow::Render,
        _ => return None,
    };
    let enumerator_key = PROPERTYKEY {
        fmtid: DEVPKEY_Device_EnumeratorName.fmtid,
        pid: DEVPKEY_Device_EnumeratorName.pid,
    };
    Some(Endpoint {
        id: id_of(d)?,
        name: property(d, &PKEY_Device_FriendlyName),
        flow,
        enumerator: property(d, &enumerator_key),
        adapter: property(d, &PKEY_DeviceInterface_FriendlyName),
    })
}

/// Apps recording endpoint `id` now (this process left out).
fn recording(e: &IMMDeviceEnumerator, id: &str) -> u32 {
    let own = std::process::id();
    // SAFETY: COM calls on live objects; every result is checked.
    unsafe {
        let Ok(device) = e.GetDevice(&HSTRING::from(id)) else {
            return 0;
        };
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            return 0;
        };
        let Ok(sessions) = manager.GetSessionEnumerator() else {
            return 0;
        };
        let mut n = 0;
        for i in 0..sessions.GetCount().unwrap_or(0) {
            let Some(s) = sessions
                .GetSession(i)
                .ok()
                .and_then(|s| s.cast::<IAudioSessionControl2>().ok())
            else {
                continue;
            };
            let active = s.GetState().is_ok_and(|st| st == AudioSessionStateActive);
            let pid = s.GetProcessId().unwrap_or(0);
            if active && pid != own {
                n += 1;
            }
        }
        n
    }
}

/// Reads the endpoints now.
pub fn snapshot(e: &IMMDeviceEnumerator) -> Snapshot {
    let mut endpoints = Vec::new();
    // SAFETY: COM calls on live objects; every result is checked.
    unsafe {
        if let Ok(all) = e.EnumAudioEndpoints(eAll, DEVICE_STATE_ACTIVE) {
            for i in 0..all.GetCount().unwrap_or(0) {
                if let Some(ep) = all.Item(i).ok().as_ref().and_then(endpoint) {
                    endpoints.push(ep);
                }
            }
        }
    }
    let default = |flow| {
        // SAFETY: as above.
        unsafe { e.GetDefaultAudioEndpoint(flow, eConsole) }
            .ok()
            .as_ref()
            .and_then(id_of)
    };
    let mut snap = Snapshot {
        endpoints,
        default_capture: default(eCapture),
        default_render: default(eRender),
        consumers: 0,
    };
    if let Some(mic) = snap.own(Flow::Capture).map(|m| m.id.clone()) {
        snap.consumers = recording(e, &mic);
    }
    snap
}
