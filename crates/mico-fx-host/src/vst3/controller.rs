use mico_ipc::{ParamInfo, ParamKind};
use std::cell::{Cell, RefCell};
use std::ptr;

use rtrb::Producer;
use vst3::Steinberg::Vst::{
    IComponent, IComponentHandler, IComponentHandlerTrait, IComponentTrait, IConnectionPoint,
    IConnectionPointTrait, IEditController, IEditControllerTrait, IHostApplication, ParamID,
    ParamValue, RestartFlags_,
};
use vst3::Steinberg::{
    FUnknown, IPlugView, IPluginBaseTrait, IPluginFactory, IPluginFactoryTrait, TUID,
    kInvalidArgument, kResultOk, tresult,
};
use vst3::{Class, ComPtr, ComWrapper, Interface};

use super::editor::Editor;
use super::processor::check;
use crate::effect::MainThreadHandle;

pub(super) type Change = (ParamID, ParamValue);

struct Handler {
    edits: RefCell<Producer<Change>>,
    refresh: Cell<bool>,
}

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> tresult {
        if !value.is_finite() {
            return kInvalidArgument;
        }
        if self
            .edits
            .borrow_mut()
            .push((id, value.clamp(0.0, 1.0)))
            .is_err()
        {
            self.refresh.set(true);
        }
        kResultOk
    }

    unsafe fn endEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn restartComponent(&self, flags: i32) -> tresult {
        if flags & RestartFlags_::kParamValuesChanged != 0 {
            self.refresh.set(true);
        }
        kResultOk
    }
}

pub(super) struct Controller {
    view: Option<Editor>,
    controller: ComPtr<IEditController>,
    connection: Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)>,
    separate: bool,
    handler: ComWrapper<Handler>,
    refresh_index: i32,
    title: String,
}

impl Controller {
    pub(super) fn load(
        factory: &ComPtr<IPluginFactory>,
        component: &ComPtr<IComponent>,
        host: &ComPtr<IHostApplication>,
        edits: Producer<Change>,
        title: &str,
    ) -> Result<Self, String> {
        // SAFETY: Factory, active component and host outlive the returned controller. All
        // controller operations run on the host main thread.
        unsafe {
            let (controller, separate) =
                if let Some(controller) = component.cast::<IEditController>() {
                    (controller, false)
                } else {
                    let mut id: TUID = [0; 16];
                    check(component.getControllerClassId(&mut id), "find controller")?;
                    let mut raw = ptr::null_mut();
                    check(
                        factory.createInstance(
                            id.as_ptr(),
                            IEditController::IID.as_ptr().cast(),
                            &mut raw,
                        ),
                        "create controller",
                    )?;
                    let controller = ComPtr::<IEditController>::from_raw(raw.cast())
                        .ok_or("no VST3 controller")?;
                    check(
                        controller.initialize(host.as_ptr().cast::<FUnknown>()),
                        "initialize controller",
                    )?;
                    (controller, true)
                };
            let handler = ComWrapper::new(Handler {
                edits: RefCell::new(edits),
                refresh: Cell::new(false),
            });
            let mut result = Self {
                view: None,
                controller,
                connection: None,
                separate,
                handler,
                refresh_index: i32::MAX,
                title: format!("{title} — Mico"),
            };
            let handler = result.handler.to_com_ptr::<IComponentHandler>().unwrap();
            check(
                result.controller.setComponentHandler(handler.as_ptr()),
                "set component handler",
            )?;
            if separate
                && let Some(processor) = component.cast::<IConnectionPoint>()
                && let Some(editor) = result.controller.cast::<IConnectionPoint>()
            {
                check(
                    processor.connect(editor.as_ptr()),
                    "connect processor to controller",
                )?;
                if let Err(error) = check(
                    editor.connect(processor.as_ptr()),
                    "connect controller to processor",
                ) {
                    processor.disconnect(editor.as_ptr());
                    return Err(error);
                }
                result.connection = Some((processor, editor));
            }
            Ok(result)
        }
    }

    pub(super) fn parameters(&self) -> Vec<(ParamInfo, f32)> {
        use vst3::Steinberg::Vst::ParameterInfo_::ParameterFlags_;
        // SAFETY: The controller is queried on the main thread with writable value storage.
        unsafe {
            (0..self.controller.getParameterCount())
                .filter_map(|index| {
                    let mut info = std::mem::zeroed();
                    if self.controller.getParameterInfo(index, &mut info) != kResultOk
                        || info.flags & ParameterFlags_::kIsReadOnly != 0
                        || info.flags & ParameterFlags_::kIsHidden != 0
                    {
                        return None;
                    }
                    let utf16 = |text: &[u16]| {
                        String::from_utf16_lossy(text.split(|&c| c == 0).next().unwrap_or_default())
                    };
                    Some((
                        ParamInfo {
                            key: info.id.to_string(),
                            name: utf16(&info.title),
                            min: 0.0,
                            max: 1.0,
                            default: info.defaultNormalizedValue as f32,
                            unit: String::new(),
                            kind: if info.stepCount == 1 {
                                ParamKind::Toggle
                            } else {
                                ParamKind::Float
                            },
                            choices: Vec::new(),
                            widget: None,
                            log: false,
                        },
                        self.controller.getParamNormalized(info.id) as f32,
                    ))
                })
                .collect()
        }
    }

    fn refresh_parameters(&mut self) {
        if self.handler.refresh.replace(false) {
            self.refresh_index = 0;
        }
        // SAFETY: The edit controller is live and queried on the main thread.
        unsafe {
            let count = self.controller.getParameterCount();
            let mut queue = self.handler.edits.borrow_mut();
            while self.refresh_index < count {
                let mut info = std::mem::zeroed();
                if self
                    .controller
                    .getParameterInfo(self.refresh_index, &mut info)
                    == kResultOk
                    && queue
                        .push((info.id, self.controller.getParamNormalized(info.id)))
                        .is_err()
                {
                    break;
                }
                self.refresh_index += 1;
            }
        }
    }
}

impl MainThreadHandle for Controller {
    fn idle(&mut self) {
        if self.view.as_ref().is_some_and(Editor::idle) {
            self.view = None;
        }
        self.refresh_parameters();
    }

    fn open_editor(&mut self) -> Result<(), String> {
        if let Some(view) = &self.view {
            view.raise();
            return Ok(());
        }
        // SAFETY: The editor is owned by this main-thread controller handle.
        let view = unsafe {
            ComPtr::<IPlugView>::from_raw(self.controller.createView(c"editor".as_ptr()))
        }
        .ok_or("the plugin has no native editor")?;
        self.view = Some(Editor::open(view, &self.title)?);
        Ok(())
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.view = None;
        // SAFETY: The editor is gone and the processor component is still alive.
        unsafe {
            if let Some((processor, editor)) = &self.connection {
                editor.disconnect(processor.as_ptr());
                processor.disconnect(editor.as_ptr());
            }
            self.controller.setComponentHandler(ptr::null_mut());
            if self.separate {
                self.controller.terminate();
            }
        }
    }
}
