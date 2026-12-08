//! What the daemon and the driver agree on.

/// The UID of Mico Mic's device.
pub const DEVICE_UID: &str = "mico.virtual-mic";
/// The device's name in other apps.
pub const DEVICE_NAME: &str = "Mico Mic";
pub const MANUFACTURER: &str = "Mico the Micophone";

/// The engine's sample rate: the device runs at this rate only.
pub const SAMPLE_RATE: f64 = 48_000.0;
/// Stereo in both directions.
pub const CHANNELS: u32 = 2;

/// Custom property of the device: how many apps record Mico Mic (a CFNumber; read only).
pub const CONSUMERS_PROPERTY: u32 = u32::from_be_bytes(*b"mcon");
/// Custom property of the device: the daemon's process id (a CFNumber; the daemon sets it), so
/// its own I/O is not counted as an app recording.
pub const OWNER_PROPERTY: u32 = u32::from_be_bytes(*b"mown");

/// The factory function the bundle's Info.plist names.
pub const FACTORY_FUNCTION: &str = "MicoMicFactory";
/// `kAudioServerPlugInTypeUUID`: the plug-in type Core Audio loads.
pub const PLUGIN_TYPE_UUID: &str = "443ABAB8-E7B3-491A-B985-BEB9187030DB";
/// The CFPlugIn factory UUID in the bundle's Info.plist.
pub const FACTORY_UUID: &str = "6F2D1C4B-8E1A-4E8B-9C55-0A7D3B1E2F61";
