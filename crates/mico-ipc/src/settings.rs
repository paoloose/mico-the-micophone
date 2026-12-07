//! Settings that are not part of the patch (`get_settings`, `set_settings`). Since 2.1.

use serde::{Deserialize, Serialize};

/// When the real microphone is open.
pub const MIC_OPEN: [&str; 2] = ["on-demand", "always"];
/// How a stereo microphone becomes Mico's mono voice.
pub const MIC_CHANNEL_MODES: [&str; 3] = ["mono-mix", "left", "right"];

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Settings {
    /// One of [`MIC_OPEN`]: `on-demand` opens the mic only while an app records Mico Mic
    /// (or you hear yourself, or Test mic is on).
    pub mic_open: String,
    /// One of [`MIC_CHANNEL_MODES`].
    pub mic_channel_mode: String,
    /// What the daemon logs, e.g. `info` or `info,mico_fx=debug` (not saved).
    pub log_level: String,
    /// Where these and the other settings are saved.
    pub config_file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
}

/// The settings to change; the rest stay.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_open: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_channel_mode: Option<String>,
}
