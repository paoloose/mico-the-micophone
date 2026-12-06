//! A representative v0.1 profile (`fixtures/profile-v0.1`) for migration, GUI and acceptance
//! tests.
//!
//! - **Effects**: two Input Sensitivity instances on the mic. The first is on (threshold
//!   -60 dB, passes the -12 dBFS test tone); the second is off with threshold -6 dB, so if
//!   its off state were lost the mic tone would disappear.
//! - **Levels**: clips to the call -6 dB, clips in the headphones -9 dB, hear myself -12 dB.
//! - **Clips** (normalisation off, so levels are exact): each a sine at its own frequency.

use std::io;
use std::path::Path;

pub const AIRHORN: &str = "01JFXC1P00000000000000AHRN";
pub const WHISPER: &str = "01JFXC1P00000000000000WHSP";
pub const AMBIENCE: &str = "01JFXC1P00000000000000AMBN";
pub const GATE_ON: &str = "01JFXEFX00000000000000GATE";
pub const GATE_OFF: &str = "01JFXEFX0000000000000GATE2";
pub const INPUT_SENSITIVITY: &str = "clap:site.paoloose.apps.mico.input-sensitivity";

/// Route both, restart: 2 kHz at -12 dBFS, 1.5 s.
pub const AIRHORN_HZ: f32 = 2000.0;
/// Headphones only, overlap, -3 dB: 3150 Hz at -12 dBFS, 3 s. Must never reach the call.
pub const WHISPER_HZ: f32 = 3150.0;
/// Call only, toggle: 600 Hz at -12 dBFS, 8 s.
pub const AMBIENCE_HZ: f32 = 600.0;
pub const CLIP_DBFS: f32 = -12.0;

const CONFIG: &str = include_str!("../fixtures/profile-v0.1/config.toml");
const LIBRARY: &str = include_str!("../fixtures/profile-v0.1/library.toml");

/// Writes the profile below XDG-style homes: `config_home/mico/config.toml`,
/// `data_home/mico/library.toml` and the clips in `data_home/mico/clips/`. For an
/// [`crate::stack::AudioStack`], pass `stack.dir()/config` and `stack.dir()/data`.
pub fn install_v0_1(config_home: &Path, data_home: &Path) -> io::Result<()> {
    let cfg = config_home.join("mico");
    let data = data_home.join("mico");
    write_v0_1(&cfg, &data)
}

/// The same into one `MICO_HOME` directory.
pub fn install_v0_1_home(mico_home: &Path) -> io::Result<()> {
    write_v0_1(mico_home, mico_home)
}

fn write_v0_1(cfg: &Path, data: &Path) -> io::Result<()> {
    std::fs::create_dir_all(cfg)?;
    std::fs::create_dir_all(data.join("clips"))?;
    std::fs::write(cfg.join("config.toml"), CONFIG)?;
    std::fs::write(data.join("library.toml"), LIBRARY)?;
    for (id, hz, secs) in [
        (AIRHORN, AIRHORN_HZ, 1.5),
        (WHISPER, WHISPER_HZ, 3.0),
        (AMBIENCE, AMBIENCE_HZ, 8.0),
    ] {
        let tone = crate::signal::sine(hz, CLIP_DBFS, (48_000.0 * secs) as usize);
        crate::wav::write_mono(&data.join("clips").join(format!("{id}.wav")), &tone)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn writes_a_complete_profile() {
        let d = tempfile::tempdir().unwrap();
        super::install_v0_1_home(d.path()).unwrap();
        for f in ["config.toml", "library.toml"] {
            assert!(d.path().join(f).is_file(), "{f}");
        }
        let clips = std::fs::read_dir(d.path().join("clips")).unwrap().count();
        assert_eq!(clips, 3);
    }
}
