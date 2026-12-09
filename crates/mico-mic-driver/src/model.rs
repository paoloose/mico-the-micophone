//! The driver's objects and their properties, as plain values. The macOS layer turns a
//! [`Value`] into the bytes Core Audio asks for; `driver.rs` checks these codes against
//! Apple's constants at compile time.

use crate::protocol::{
    CHANNELS, CONSUMERS_PROPERTY, DEVICE_NAME, DEVICE_UID, MANUFACTURER, OWNER_PROPERTY,
    SAMPLE_RATE,
};
use crate::ring::RING_FRAMES;

const fn code(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

/// The driver's objects.
pub const PLUGIN: u32 = 1;
pub const DEVICE: u32 = 2;
pub const INPUT_STREAM: u32 = 3;
pub const OUTPUT_STREAM: u32 = 4;

pub mod scope {
    use super::code;
    pub const GLOBAL: u32 = code(b"glob");
    pub const INPUT: u32 = code(b"inpt");
    pub const OUTPUT: u32 = code(b"outp");
}

pub mod class {
    use super::code;
    pub const OBJECT: u32 = code(b"aobj");
    pub const PLUGIN: u32 = code(b"aplg");
    pub const DEVICE: u32 = code(b"adev");
    pub const STREAM: u32 = code(b"astr");
}

/// Property selectors.
pub mod sel {
    use super::code;
    pub const BASE_CLASS: u32 = code(b"bcls");
    pub const CLASS: u32 = code(b"clas");
    pub const OWNER: u32 = code(b"stdv");
    pub const NAME: u32 = code(b"lnam");
    pub const MANUFACTURER: u32 = code(b"lmak");
    pub const OWNED_OBJECTS: u32 = code(b"ownd");
    pub const CUSTOM_PROPERTY_INFO: u32 = code(b"cust");
    pub const CONTROL_LIST: u32 = code(b"ctrl");
    pub const DEVICE_LIST: u32 = code(b"dev#");
    pub const TRANSLATE_UID: u32 = code(b"uidd");
    pub const RESOURCE_BUNDLE: u32 = code(b"rsrc");
    pub const DEVICE_UID: u32 = code(b"uid ");
    pub const MODEL_UID: u32 = code(b"muid");
    pub const TRANSPORT_TYPE: u32 = code(b"tran");
    pub const RELATED_DEVICES: u32 = code(b"akin");
    pub const CLOCK_DOMAIN: u32 = code(b"clkd");
    pub const IS_ALIVE: u32 = code(b"livn");
    pub const IS_RUNNING: u32 = code(b"goin");
    pub const CAN_BE_DEFAULT: u32 = code(b"dflt");
    pub const CAN_BE_DEFAULT_SYSTEM: u32 = code(b"sflt");
    pub const LATENCY: u32 = code(b"ltnc");
    pub const STREAMS: u32 = code(b"stm#");
    pub const SAFETY_OFFSET: u32 = code(b"saft");
    pub const NOMINAL_SAMPLE_RATE: u32 = code(b"nsrt");
    pub const AVAILABLE_SAMPLE_RATES: u32 = code(b"nsr#");
    pub const IS_HIDDEN: u32 = code(b"hidn");
    pub const ZERO_TIME_STAMP_PERIOD: u32 = code(b"ring");
    pub const PREFERRED_CHANNELS_FOR_STEREO: u32 = code(b"dch2");
    pub const STREAM_IS_ACTIVE: u32 = code(b"sact");
    pub const STREAM_DIRECTION: u32 = code(b"sdir");
    pub const STREAM_TERMINAL_TYPE: u32 = code(b"term");
    pub const STREAM_STARTING_CHANNEL: u32 = code(b"schn");
    pub const STREAM_VIRTUAL_FORMAT: u32 = code(b"sfmt");
    pub const STREAM_PHYSICAL_FORMAT: u32 = code(b"pft ");
    pub const STREAM_AVAILABLE_VIRTUAL_FORMATS: u32 = code(b"sfma");
    pub const STREAM_AVAILABLE_PHYSICAL_FORMATS: u32 = code(b"pfta");
}

pub const TRANSPORT_VIRTUAL: u32 = code(b"virt");
pub const TERMINAL_MICROPHONE: u32 = code(b"micr");
pub const TERMINAL_LINE: u32 = code(b"line");
/// `kAudioServerPlugInCustomPropertyDataTypeCFPropertyList`.
pub const CUSTOM_TYPE_PLIST: u32 = code(b"plst");

/// A property's value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    U32(u32),
    F64(f64),
    /// AudioObjectIDs.
    Ids(Vec<u32>),
    U32s(Vec<u32>),
    /// A CFString.
    Str(&'static str),
    /// A CFNumber (custom properties are property lists).
    Number(i32),
    /// The stream format: f32, interleaved stereo, [`SAMPLE_RATE`].
    Format,
    /// The one available stream format with its rate range.
    Formats,
    /// AudioValueRanges.
    Ranges(Vec<(f64, f64)>),
    /// Custom properties: (selector, data type, qualifier type).
    CustomInfo(Vec<(u32, u32, u32)>),
}

/// Why a property cannot be read or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    UnknownObject,
    UnknownProperty,
    /// Exists but cannot be set.
    ReadOnly,
}

/// The device's changing state, as the properties report it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct State {
    pub running: bool,
    pub consumers: u32,
    pub owner: Option<i32>,
}

fn streams(scope: u32) -> Vec<u32> {
    match scope {
        scope::INPUT => vec![INPUT_STREAM],
        scope::OUTPUT => vec![OUTPUT_STREAM],
        _ => vec![INPUT_STREAM, OUTPUT_STREAM],
    }
}

/// Reads `selector` (in `scope`) of `object`.
pub fn get(object: u32, selector: u32, scope: u32, state: &State) -> Result<Value, Refused> {
    use Value::*;
    let common = |class_id: u32, owner: u32| match selector {
        sel::BASE_CLASS => Some(U32(class::OBJECT)),
        sel::CLASS => Some(U32(class_id)),
        sel::OWNER => Some(U32(owner)),
        _ => None,
    };
    match object {
        PLUGIN => common(class::PLUGIN, 0).map(Ok).unwrap_or(match selector {
            sel::MANUFACTURER => Ok(Str(MANUFACTURER)),
            sel::OWNED_OBJECTS | sel::DEVICE_LIST => Ok(Ids(vec![DEVICE])),
            sel::RESOURCE_BUNDLE => Ok(Str("")),
            _ => Err(Refused::UnknownProperty),
        }),
        DEVICE => common(class::DEVICE, PLUGIN)
            .map(Ok)
            .unwrap_or(match selector {
                sel::NAME => Ok(Str(DEVICE_NAME)),
                sel::MANUFACTURER => Ok(Str(MANUFACTURER)),
                sel::OWNED_OBJECTS | sel::STREAMS => Ok(Ids(streams(scope))),
                sel::DEVICE_UID => Ok(Str(DEVICE_UID)),
                sel::MODEL_UID => Ok(Str("mico.virtual-mic.model")),
                sel::TRANSPORT_TYPE => Ok(U32(TRANSPORT_VIRTUAL)),
                sel::RELATED_DEVICES => Ok(Ids(vec![DEVICE])),
                sel::CLOCK_DOMAIN | sel::LATENCY | sel::SAFETY_OFFSET | sel::IS_HIDDEN => {
                    Ok(U32(0))
                }
                sel::IS_ALIVE => Ok(U32(1)),
                sel::IS_RUNNING => Ok(U32(u32::from(state.running))),
                // apps may pick it as their microphone, but it is never the system's output
                sel::CAN_BE_DEFAULT => Ok(U32(u32::from(scope == scope::INPUT))),
                sel::CAN_BE_DEFAULT_SYSTEM => Ok(U32(0)),
                sel::NOMINAL_SAMPLE_RATE => Ok(F64(SAMPLE_RATE)),
                sel::AVAILABLE_SAMPLE_RATES => Ok(Ranges(vec![(SAMPLE_RATE, SAMPLE_RATE)])),
                sel::ZERO_TIME_STAMP_PERIOD => Ok(U32(RING_FRAMES as u32)),
                sel::PREFERRED_CHANNELS_FOR_STEREO => Ok(U32s(vec![1, 2])),
                sel::CONTROL_LIST => Ok(Ids(Vec::new())),
                sel::CUSTOM_PROPERTY_INFO => Ok(CustomInfo(vec![
                    (CONSUMERS_PROPERTY, CUSTOM_TYPE_PLIST, 0),
                    (OWNER_PROPERTY, CUSTOM_TYPE_PLIST, 0),
                ])),
                CONSUMERS_PROPERTY => Ok(Number(state.consumers as i32)),
                OWNER_PROPERTY => Ok(Number(state.owner.unwrap_or(0))),
                _ => Err(Refused::UnknownProperty),
            }),
        INPUT_STREAM | OUTPUT_STREAM => {
            let input = object == INPUT_STREAM;
            common(class::STREAM, DEVICE)
                .map(Ok)
                .unwrap_or(match selector {
                    sel::NAME => Ok(Str(if input { "Mico Mic In" } else { "Mico Mic Out" })),
                    sel::OWNED_OBJECTS => Ok(Ids(Vec::new())),
                    sel::STREAM_IS_ACTIVE => Ok(U32(1)),
                    sel::STREAM_DIRECTION => Ok(U32(u32::from(input))),
                    sel::STREAM_TERMINAL_TYPE => Ok(U32(if input {
                        TERMINAL_MICROPHONE
                    } else {
                        TERMINAL_LINE
                    })),
                    sel::STREAM_STARTING_CHANNEL => Ok(U32(1)),
                    sel::LATENCY => Ok(U32(0)),
                    sel::STREAM_VIRTUAL_FORMAT | sel::STREAM_PHYSICAL_FORMAT => Ok(Format),
                    sel::STREAM_AVAILABLE_VIRTUAL_FORMATS
                    | sel::STREAM_AVAILABLE_PHYSICAL_FORMATS => Ok(Formats),
                    _ => Err(Refused::UnknownProperty),
                })
        }
        _ => Err(Refused::UnknownObject),
    }
}

/// Whether `selector` of `object` exists.
pub fn has(object: u32, selector: u32, scope: u32) -> bool {
    // translating a UID needs a qualifier, so it is not read here
    (object == PLUGIN && selector == sel::TRANSLATE_UID)
        || get(object, selector, scope, &State::default()).is_ok()
}

/// Whether `selector` of `object` can be set: only the daemon's process id.
pub fn settable(object: u32, selector: u32, scope: u32) -> Result<bool, Refused> {
    if !has(object, selector, scope) {
        return Err(if object > OUTPUT_STREAM || object == 0 {
            Refused::UnknownObject
        } else {
            Refused::UnknownProperty
        });
    }
    Ok(object == DEVICE && selector == OWNER_PROPERTY)
}

/// The device for a UID (`kAudioPlugInPropertyTranslateUIDToDevice`); 0 when unknown.
pub fn translate_uid(uid: &str) -> u32 {
    if uid == DEVICE_UID { DEVICE } else { 0 }
}

/// Channels per stream.
pub const STREAM_CHANNELS: u32 = CHANNELS;

#[cfg(test)]
mod tests {
    use super::*;

    const S: State = State {
        running: false,
        consumers: 0,
        owner: None,
    };

    #[test]
    fn the_object_tree_is_plugin_device_two_streams() {
        assert_eq!(
            get(PLUGIN, sel::DEVICE_LIST, scope::GLOBAL, &S),
            Ok(Value::Ids(vec![DEVICE]))
        );
        assert_eq!(
            get(DEVICE, sel::OWNER, scope::GLOBAL, &S),
            Ok(Value::U32(PLUGIN))
        );
        assert_eq!(
            get(DEVICE, sel::STREAMS, scope::GLOBAL, &S),
            Ok(Value::Ids(vec![INPUT_STREAM, OUTPUT_STREAM]))
        );
        assert_eq!(
            get(DEVICE, sel::STREAMS, scope::INPUT, &S),
            Ok(Value::Ids(vec![INPUT_STREAM]))
        );
        assert_eq!(
            get(OUTPUT_STREAM, sel::STREAM_DIRECTION, scope::GLOBAL, &S),
            Ok(Value::U32(0))
        );
        assert_eq!(
            get(INPUT_STREAM, sel::STREAM_DIRECTION, scope::GLOBAL, &S),
            Ok(Value::U32(1))
        );
        assert_eq!(
            get(9, sel::CLASS, scope::GLOBAL, &S),
            Err(Refused::UnknownObject)
        );
    }

    #[test]
    fn it_is_a_microphone_never_the_system_output() {
        assert_eq!(
            get(DEVICE, sel::CAN_BE_DEFAULT, scope::INPUT, &S),
            Ok(Value::U32(1))
        );
        assert_eq!(
            get(DEVICE, sel::CAN_BE_DEFAULT, scope::OUTPUT, &S),
            Ok(Value::U32(0))
        );
        assert_eq!(
            get(DEVICE, sel::DEVICE_UID, scope::GLOBAL, &S),
            Ok(Value::Str(DEVICE_UID))
        );
        assert_eq!(translate_uid(DEVICE_UID), DEVICE);
        assert_eq!(translate_uid("other"), 0);
    }

    #[test]
    fn the_daemon_reads_consumers_and_sets_its_pid() {
        let s = State {
            running: true,
            consumers: 3,
            owner: Some(42),
        };
        assert_eq!(
            get(DEVICE, CONSUMERS_PROPERTY, scope::GLOBAL, &s),
            Ok(Value::Number(3))
        );
        assert_eq!(
            get(DEVICE, sel::IS_RUNNING, scope::GLOBAL, &s),
            Ok(Value::U32(1))
        );
        assert_eq!(settable(DEVICE, OWNER_PROPERTY, scope::GLOBAL), Ok(true));
        assert_eq!(
            settable(DEVICE, CONSUMERS_PROPERTY, scope::GLOBAL),
            Ok(false)
        );
        assert_eq!(
            settable(DEVICE, sel::NOMINAL_SAMPLE_RATE, scope::GLOBAL),
            Ok(false)
        );
        assert_eq!(
            settable(DEVICE, code(b"nope"), scope::GLOBAL),
            Err(Refused::UnknownProperty)
        );
        assert!(has(PLUGIN, sel::TRANSLATE_UID, scope::GLOBAL));
    }
}
