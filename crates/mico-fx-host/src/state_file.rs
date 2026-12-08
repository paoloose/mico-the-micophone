//! Saved plugin state for CLAP and LV2 instances (VST3 keeps its own format, see
//! `vst3::state`): `MICO-CS1`, the plugin reference (so another plugin under the same node id
//! never gets it), then the plugin's bytes. Written to a temporary file and renamed, so a
//! crash never leaves half a state.

use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"MICO-CS1";
/// The largest state accepted from a plugin.
pub(crate) const MAX_STATE: usize = 64 << 20;

/// Where node `id`'s state is kept under `root` (`format` is `clap` or `lv2`).
pub(crate) fn path(root: &Path, id: &str, format: &str) -> Option<PathBuf> {
    (!id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then(|| root.join(format!("{id}-{format}.state")))
}

/// The state saved at `path` for plugin `reference`, if any.
pub(crate) fn read(path: &Path, reference: &str) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    let rest = bytes.strip_prefix(MAGIC.as_slice())?;
    let len = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    let (name, state) = rest.get(4..)?.split_at_checked(len)?;
    (name == reference.as_bytes()).then(|| state.to_vec())
}

pub(crate) fn write(path: &Path, reference: &str, state: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut out = Vec::with_capacity(state.len() + reference.len() + 12);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(reference.len() as u32).to_le_bytes());
    out.extend_from_slice(reference.as_bytes());
    out.extend_from_slice(state);
    let tmp = path.with_extension("state.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_is_read_back_only_for_its_plugin() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(dir.path(), "fx-1", "lv2").unwrap();
        write(&p, "lv2:urn:a", b"hello").unwrap();
        assert_eq!(read(&p, "lv2:urn:a").as_deref(), Some(&b"hello"[..]));
        assert_eq!(read(&p, "lv2:urn:b"), None);
        assert_eq!(path(dir.path(), "../x", "lv2"), None);
    }
}
