//! VST3 editors on Windows are not embedded yet (their window frame is X11-only): opening one
//! says so. Nothing of this type is ever made.

use vst3::ComPtr;
use vst3::Steinberg::IPlugView;

pub(super) enum Editor {}

impl Editor {
    pub(super) fn open(_view: ComPtr<IPlugView>, _title: &str) -> Result<Self, String> {
        Err("VST3 plugin windows are not available on Windows yet".into())
    }

    pub(super) fn idle(&mut self) -> bool {
        match *self {}
    }

    pub(super) fn raise(&self) {
        match *self {}
    }
}
