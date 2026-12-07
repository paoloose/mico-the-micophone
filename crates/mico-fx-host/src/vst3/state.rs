//! VST3 component and controller snapshots, stored separately from the routing graph.

use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use vst3::Steinberg::{
    IBStream, IBStreamTrait, kInvalidArgument, kResultFalse, kResultOk, tresult,
};
use vst3::{Class, ComPtr, ComWrapper};

const MAGIC: &[u8; 8] = b"MICO-VS1";
const MAX_STATE: usize = 16 * 1024 * 1024;

pub(super) struct Stream(RefCell<Cursor<Vec<u8>>>);

impl Stream {
    pub(super) fn new(bytes: Vec<u8>) -> ComWrapper<Self> {
        ComWrapper::new(Self(RefCell::new(Cursor::new(bytes))))
    }

    pub(super) fn interface(stream: &ComWrapper<Self>) -> ComPtr<IBStream> {
        stream
            .to_com_ptr::<IBStream>()
            .expect("VST3 stream interface")
    }

    pub(super) fn bytes(&self) -> Vec<u8> {
        self.0.borrow().get_ref().clone()
    }
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, size: i32, count: *mut i32) -> tresult {
        if size < 0 || (size > 0 && buffer.is_null()) {
            return kInvalidArgument;
        }
        // SAFETY: The SDK caller provides storage for the requested bytes and optional count.
        unsafe {
            let bytes = if size == 0 {
                &mut []
            } else {
                std::slice::from_raw_parts_mut(buffer.cast(), size as usize)
            };
            let read = self.0.borrow_mut().read(bytes).unwrap_or(0);
            if !count.is_null() {
                count.write(read as i32);
            }
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, size: i32, count: *mut i32) -> tresult {
        if !count.is_null() {
            // SAFETY: The optional count is writable according to the SDK.
            unsafe { count.write(0) };
        }
        if size < 0 || (size > 0 && buffer.is_null()) {
            return kInvalidArgument;
        }
        let mut cursor = self.0.borrow_mut();
        if cursor.position() + size as u64 > MAX_STATE as u64 {
            return kResultFalse;
        }
        if size != 0 {
            // SAFETY: The caller provides readable input and a writable optional count.
            unsafe {
                let bytes = std::slice::from_raw_parts(buffer.cast(), size as usize);
                if cursor.write_all(bytes).is_err() {
                    return kResultFalse;
                }
                if !count.is_null() {
                    count.write(size);
                }
            }
        }
        kResultOk
    }

    unsafe fn seek(&self, offset: i64, mode: i32, result: *mut i64) -> tresult {
        let mut cursor = self.0.borrow_mut();
        let base = match mode {
            0 => 0,
            1 => cursor.position() as i64,
            2 => cursor.get_ref().len() as i64,
            _ => return kInvalidArgument,
        };
        let Some(position) = base
            .checked_add(offset)
            .filter(|pos| (0..=MAX_STATE as i64).contains(pos))
        else {
            return kInvalidArgument;
        };
        if cursor.seek(SeekFrom::Start(position as u64)).is_err() {
            return kResultFalse;
        }
        if !result.is_null() {
            // SAFETY: The SDK provides a writable optional result.
            unsafe { result.write(position) };
        }
        kResultOk
    }

    unsafe fn tell(&self, result: *mut i64) -> tresult {
        if result.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: The result is writable according to the SDK.
        unsafe { result.write(self.0.borrow().position() as i64) };
        kResultOk
    }
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub component: Vec<u8>,
    pub controller: Vec<u8>,
}

impl Snapshot {
    pub fn read(path: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take((16 + MAX_STATE * 2 + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() < 16 || &bytes[..8] != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid plugin state header",
            ));
        }
        let component = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let controller = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        if component > MAX_STATE
            || controller > MAX_STATE
            || bytes.len() != 16 + component + controller
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid plugin state size",
            ));
        }
        Ok(Self {
            component: bytes[16..16 + component].to_vec(),
            controller: bytes[16 + component..].to_vec(),
        })
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(MAGIC)?;
        temp.write_all(&(self.component.len() as u32).to_le_bytes())?;
        temp.write_all(&(self.controller.len() as u32).to_le_bytes())?;
        temp.write_all(&self.component)?;
        temp.write_all(&self.controller)?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|err| err.error)?;
        Ok(())
    }
}

pub(crate) fn instance_path(root: &Path, id: &str, reference: &str) -> Option<PathBuf> {
    let class = reference.strip_prefix("vst3:")?;
    if class.len() != 32
        || !class.bytes().all(|b| b.is_ascii_hexdigit())
        || id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    Some(root.join(format!("{id}-{class}.state")))
}
