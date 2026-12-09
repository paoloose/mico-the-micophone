//! Tintable Phosphor Regular icons. Source and license are recorded with the assets.

use egui::{Button, Color32, Response, Role, TextureHandle, Ui, Vec2, WidgetInfo};

macro_rules! icons {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug)]
        pub(crate) enum Icon { $($variant),+ }

        impl Icon {
            #[cfg(test)]
            const ALL: &[Self] = &[$(Self::$variant),+];

            fn asset(self) -> (&'static str, &'static [u8]) {
                match self {
                    $(Self::$variant => ($name, include_bytes!(concat!("../assets/icons/", $name, ".png")))),+
                }
            }
        }
    };
}

icons! {
    Import => "folder-open", Stop => "stop", Play => "play", Pause => "pause",
    Repeat => "repeat", Undo => "arrow-counter-clockwise", Redo => "arrow-clockwise",
    Power => "power", Close => "x", Fit => "corners-in", Signal => "waveform",
}

impl Icon {
    pub(crate) fn image(self, ui: &Ui, tint: Color32, size: f32) -> egui::Image<'static> {
        let (name, bytes) = self.asset();
        let id = egui::Id::unique(("mico-icon", name));
        let texture = ui.data_mut(|data| data.get_temp::<TextureHandle>(id));
        let texture = texture.unwrap_or_else(|| {
            let pixels = eframe::icon_data::from_png_bytes(bytes).expect("bundled icon PNG");
            let image = egui::ColorImage::from_rgba_unmultiplied([64, 64], &pixels.rgba);
            let handle = ui
                .ctx()
                .load_texture(name, image, egui::TextureOptions::LINEAR);
            ui.data_mut(|data| data.insert_temp(id, handle.clone()));
            handle
        });
        egui::Image::new((texture.id(), Vec2::splat(size))).tint(tint)
    }

    /// A small frameless icon button, for dense rows.
    pub(crate) fn mini(self, ui: &mut Ui, label: &str, tint: Color32) -> Response {
        let image = self.image(ui, tint, 12.0);
        let response = ui.add_sized(
            Vec2::splat(18.0),
            Button::image(image).frame_when_inactive(false),
        );
        let name = label.to_string();
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
        response.on_hover_text(label)
    }

    pub(crate) fn button(self, ui: &mut Ui, label: &str) -> Response {
        self.toggle(ui, label, false, crate::theme::TEXT)
    }

    pub(crate) fn toggle(
        self,
        ui: &mut Ui,
        label: &str,
        selected: bool,
        tint: Color32,
    ) -> Response {
        let image = self.image(ui, tint, 16.0);
        let response = ui.add_sized(
            Vec2::splat(28.0),
            Button::image(image)
                .selected(selected)
                .frame_when_inactive(false),
        );
        response
            .widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), selected, label));
        if response.has_focus() {
            ui.painter().rect_stroke(
                response.rect,
                6.0,
                egui::Stroke::new(1.0, crate::theme::ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        response.on_hover_text(label)
    }
}

#[cfg(test)]
mod tests {
    use super::Icon;

    #[test]
    fn embedded_icons_have_visible_alpha_masks() {
        for &icon in Icon::ALL {
            let (name, png) = icon.asset();
            let image = eframe::icon_data::from_png_bytes(png).unwrap();
            assert_eq!((image.width, image.height), (64, 64), "{name}");
            assert!(
                image.rgba.chunks_exact(4).any(|pixel| pixel == [255; 4]),
                "{name}"
            );
            assert!(
                image.rgba.chunks_exact(4).any(|pixel| pixel[3] == 0),
                "{name}"
            );
        }
    }
}
