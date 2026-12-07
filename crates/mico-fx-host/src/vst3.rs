//! Linux VST3 module discovery. Plugins are opened in the scanner subprocess.

use std::ffi::c_void;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use libloading::os::unix::Library;
use mico_ipc::{PluginFormat, PluginInfo};
use vst3::ComPtr;
use vst3::Steinberg::{
    IPluginFactory, IPluginFactoryTrait, PClassInfo, PFactoryInfo, TUID, kResultOk,
};

type ModuleEntry = unsafe extern "C" fn(*mut c_void) -> bool;
type ModuleExit = unsafe extern "C" fn() -> bool;
type GetPluginFactory = unsafe extern "C" fn() -> *mut IPluginFactory;

pub(crate) fn binary_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_owned());
    }
    let stem = path.file_stem().ok_or("VST3 bundle has no name")?;
    let directory = path
        .join("Contents")
        .join(format!("{}-linux", std::env::consts::ARCH));
    let mut name = stem.to_os_string();
    name.push(".so");
    let binary = directory.join(name);
    if binary.is_file() {
        Ok(binary)
    } else {
        Err(format!(
            "missing native VST3 binary at {}",
            binary.display()
        ))
    }
}

struct Module {
    library: Library,
    exit: ModuleExit,
}

impl Module {
    fn open(path: &Path) -> Result<Self, String> {
        let binary = binary_path(path)?;
        // SAFETY: Loading native plugins is confined to a child process. These are
        // the VST3 Linux module entry points with the signatures defined by the SDK.
        unsafe {
            let library = Library::new(&binary).map_err(|err| err.to_string())?;
            let entry: ModuleEntry = *library.get(b"ModuleEntry").map_err(|err| err.to_string())?;
            let exit: ModuleExit = *library.get(b"ModuleExit").map_err(|err| err.to_string())?;
            let handle = library.into_raw();
            let library = Library::from_raw(handle);
            if !entry(handle) {
                return Err("VST3 ModuleEntry failed".into());
            }
            Ok(Self { library, exit })
        }
    }

    // SAFETY: The returned factory must be released before this module is dropped.
    unsafe fn factory(&self) -> Result<ComPtr<IPluginFactory>, String> {
        // SAFETY: The module is initialized and exports the SDK entry point.
        unsafe {
            let get: GetPluginFactory = *self
                .library
                .get(b"GetPluginFactory")
                .map_err(|err| err.to_string())?;
            ComPtr::from_raw(get()).ok_or_else(|| "VST3 returned no plugin factory".into())
        }
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: ModuleEntry succeeded and the library is still loaded.
        unsafe { (self.exit)() };
    }
}

fn text(bytes: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = bytes
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn scan_file(path: &Path) -> Result<Vec<PluginInfo>, String> {
    let module = Module::open(path)?;
    // SAFETY: The factory does not outlive the loaded module.
    let factory = unsafe { module.factory()? };
    let mut plugins = Vec::new();
    for (mut info, id) in classes(&factory, path) {
        match processor::probe(&factory, &id) {
            Ok(layout) => {
                info.audio_inputs = layout.inputs;
                info.sidechain_inputs = layout.sidechain;
                info.audio_outputs = layout.outputs;
                info.note_input = layout.notes;
            }
            Err(error) => info.unsupported = Some(error),
        }
        plugins.push(info);
    }
    Ok(plugins)
}

fn classes(factory: &ComPtr<IPluginFactory>, path: &Path) -> Vec<(PluginInfo, TUID)> {
    // SAFETY: The borrowed factory is live and the SDK outputs point to writable storage.
    unsafe {
        let mut info: PFactoryInfo = std::mem::zeroed();
        let vendor = if factory.getFactoryInfo(&mut info) == kResultOk {
            text(&info.vendor)
        } else {
            String::new()
        };
        let count = factory.countClasses();
        let mut plugins = Vec::new();
        for index in 0..count {
            let mut class: PClassInfo = std::mem::zeroed();
            if factory.getClassInfo(index, &mut class) != kResultOk
                || text(&class.category) != "Audio Module Class"
            {
                continue;
            }
            let mut reference = String::from("vst3:");
            for byte in class.cid {
                write!(reference, "{:02x}", byte as u8).expect("writes to a string");
            }
            plugins.push((
                PluginInfo {
                    reference,
                    format: PluginFormat::Vst3,
                    name: text(&class.name),
                    vendor: vendor.clone(),
                    path: path.to_string_lossy().into_owned(),
                    note_input: false,
                    native_editor: false,
                    sidechain_inputs: 0,
                    audio_inputs: 0,
                    audio_outputs: 0,
                    params: Vec::new(),
                    meters: Vec::new(),
                    unsupported: None,
                },
                class.cid,
            ));
        }
        plugins
    }
}

mod controller;
mod editor;
mod processor;
mod state;
pub(crate) use state::instance_path;

pub(crate) use processor::Vst3Plugin;
pub use processor::render_note;
