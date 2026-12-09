//! VST3 module discovery. Plugins are opened in the scanner subprocess.
//!
//! A module starts with `ModuleEntry` on Linux, `bundleEntry` (given a `CFBundleRef`) on
//! macOS, and `InitDll` (optional) on Windows.

#[cfg(unix)]
use std::ffi::c_void;
use std::fmt::Write;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use libloading::os::unix::Library;
#[cfg(windows)]
use libloading::os::windows::Library;
use mico_ipc::{PluginFormat, PluginInfo};
use vst3::ComPtr;
use vst3::Steinberg::{
    IPluginFactory, IPluginFactoryTrait, PClassInfo, PFactoryInfo, TUID, kResultOk,
};

#[cfg(unix)]
type ModuleEntry = unsafe extern "C" fn(*mut c_void) -> bool;
type ModuleExit = unsafe extern "C" fn() -> bool;
type GetPluginFactory = unsafe extern "C" fn() -> *mut IPluginFactory;

pub(crate) fn binary_path(path: &Path) -> Result<PathBuf, String> {
    crate::bundle::binary_path(crate::bundle::Os::current(), PluginFormat::Vst3, path)
}

struct Module {
    library: Library,
    exit: ModuleExit,
    /// The CFBundle the module was entered with, released after `bundleExit`.
    #[cfg(target_os = "macos")]
    _bundle: mac::Bundle,
}

/// Windows modules without `ExitDll` have nothing to undo.
#[cfg(windows)]
unsafe extern "C" fn no_exit() -> bool {
    true
}

impl Module {
    #[cfg(windows)]
    fn open(path: &Path) -> Result<Self, String> {
        let binary = binary_path(path)?;
        // SAFETY: as on Linux, in the isolated child; `InitDll` and `ExitDll` take nothing and
        // return a bool, and both are optional.
        unsafe {
            let library = Library::new(&binary).map_err(|err| err.to_string())?;
            if let Ok(init) = library.get::<unsafe extern "C" fn() -> bool>(b"InitDll")
                && !init()
            {
                return Err("VST3 InitDll failed".into());
            }
            let exit: ModuleExit = library
                .get::<ModuleExit>(b"ExitDll")
                .map_or(no_exit as ModuleExit, |f| *f);
            Ok(Self { library, exit })
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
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

    #[cfg(target_os = "macos")]
    fn open(path: &Path) -> Result<Self, String> {
        let binary = binary_path(path)?;
        let bundle = mac::Bundle::new(path)?;
        // SAFETY: as on Linux, in the isolated child; `bundleEntry` takes the module's
        // CFBundleRef, which stays alive until after `bundleExit`.
        unsafe {
            let library = Library::new(&binary).map_err(|err| err.to_string())?;
            let entry: ModuleEntry = *library.get(b"bundleEntry").map_err(|err| err.to_string())?;
            let exit: ModuleExit = *library.get(b"bundleExit").map_err(|err| err.to_string())?;
            if !entry(bundle.as_ptr()) {
                return Err("VST3 bundleEntry failed".into());
            }
            Ok(Self {
                library,
                exit,
                _bundle: bundle,
            })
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

/// The few Core Foundation calls `bundleEntry` needs.
#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: *const c_void,
            buffer: *const u8,
            len: isize,
            is_directory: u8,
        ) -> *const c_void;
        fn CFBundleCreate(allocator: *const c_void, url: *const c_void) -> *mut c_void;
        fn CFRelease(cf: *const c_void);
    }

    pub struct Bundle(*mut c_void);

    impl Bundle {
        pub fn new(path: &Path) -> Result<Bundle, String> {
            let bytes = path.as_os_str().as_bytes();
            // SAFETY: a valid byte buffer of the given length; results are checked and the
            // URL released once the bundle holds what it needs.
            unsafe {
                let url = CFURLCreateFromFileSystemRepresentation(
                    std::ptr::null(),
                    bytes.as_ptr(),
                    bytes.len() as isize,
                    1,
                );
                if url.is_null() {
                    return Err("bad VST3 bundle path".into());
                }
                let bundle = CFBundleCreate(std::ptr::null(), url);
                CFRelease(url);
                if bundle.is_null() {
                    return Err(format!("{} is not a bundle", path.display()));
                }
                Ok(Bundle(bundle))
            }
        }

        pub fn as_ptr(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for Bundle {
        fn drop(&mut self) {
            // SAFETY: we own one reference from CFBundleCreate.
            unsafe { CFRelease(self.0) };
        }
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
#[cfg(unix)]
mod editor;
#[cfg(windows)]
#[path = "vst3/editor_windows.rs"]
mod editor;
mod processor;
mod state;
pub(crate) use state::instance_path;

pub(crate) use processor::Vst3Plugin;
pub use processor::render_note;
