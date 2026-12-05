//! `mico-fx-host`: runs effect plugins (CLAP, LV2, LADSPA) for the Mico daemon in a separate
//! process, so a plugin that crashes or hangs can never take Mico Mic down. See `mico-bridge`
//! for the protocol.

pub mod bridge;
pub mod chain;
pub mod clap;
pub mod effect;
pub mod ladspa;
pub mod lv2;
pub mod offline;
pub mod scan;
