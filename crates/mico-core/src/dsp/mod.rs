//! Building blocks: gain ramps, limiter, meters.

pub mod gain;
pub mod limiter;
pub mod meter;
pub mod scope;

pub use gain::{GainStage, SmoothedGain, db_to_lin, lin_to_db};
pub use limiter::{LimiterConfig, LookaheadLimiter};
pub use meter::{MeterBank, MeterId, MeterReading, MeterSnapshot, MeterWriter};

pub(crate) mod vocoder;
