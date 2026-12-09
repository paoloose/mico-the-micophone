//! The views a Meter module can show besides levels: a scope, a spectrum and a stereo image
//! (`mico_graph::MeterView`). The daemon computes them from the Meter's input; these draw
//! them. Flat, on the canvas color, with faint guide lines.

use egui::{Color32, CornerRadius, FontId, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2, pos2};

use crate::theme;

fn frame(ui: &mut Ui, height: f32) -> (Rect, Response) {
    let (rect, r) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(theme::RADIUS), theme::CANVAS);
    (rect, r)
}

fn guide(ui: &Ui, a: Pos2, b: Pos2) {
    ui.painter()
        .line_segment([a, b], Stroke::new(1.0, theme::LINE));
}

fn caption(ui: &Ui, at: Pos2, align: egui::Align2, text: &str) {
    ui.painter()
        .text(at, align, text, FontId::proportional(9.0), theme::DIM);
}

/// The waveform from -1 to 1 (`None`: no data yet).
pub(crate) fn scope(ui: &mut Ui, wave: Option<&[f32]>, color: Color32, label: &str) -> Response {
    let (rect, r) = frame(ui, 90.0);
    let plot = rect.shrink2(Vec2::new(4.0, 6.0));
    let y = |v: f32| plot.center().y - v.clamp(-1.0, 1.0) * plot.height() / 2.0;
    for v in [-0.5, 0.0, 0.5] {
        guide(ui, pos2(plot.left(), y(v)), pos2(plot.right(), y(v)));
    }
    if let Some(wave) = wave.filter(|w| w.len() > 1) {
        let step = plot.width() / (wave.len() - 1) as f32;
        let pts: Vec<Pos2> = wave
            .iter()
            .enumerate()
            .map(|(i, &v)| pos2(plot.left() + i as f32 * step, y(v)))
            .collect();
        ui.painter_at(rect)
            .add(egui::Shape::line(pts, Stroke::new(1.5, color)));
    }
    let text = format!("{label} scope");
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Canvas, true, &text));
    r
}

/// Bars per band from -90 to 0 dB with a peak tick each, and the frequencies under them.
pub(crate) fn spectrum(
    ui: &mut Ui,
    bands: Option<&[f32]>,
    peaks: Option<&[f32]>,
    color: Color32,
    label: &str,
) -> Response {
    let (rect, r) = frame(ui, 100.0);
    let plot = Rect::from_min_max(
        rect.min + Vec2::new(4.0, 6.0),
        rect.max - Vec2::new(4.0, 14.0),
    );
    let y = |db: f32| plot.bottom() - ((db + 90.0) / 90.0).clamp(0.0, 1.0) * plot.height();
    for db in [-18.0, -36.0, -54.0, -72.0] {
        guide(ui, pos2(plot.left(), y(db)), pos2(plot.right(), y(db)));
    }
    // the band edges are log-spaced from 20 Hz to 20 kHz: mark 100 Hz, 1 kHz and 10 kHz
    let x_of_hz = |hz: f32| plot.left() + (hz / 20.0).log10() / 3.0 * plot.width();
    for (hz, name) in [(100.0, "100"), (1000.0, "1k"), (10_000.0, "10k")] {
        let x = x_of_hz(hz);
        guide(ui, pos2(x, plot.top()), pos2(x, plot.bottom()));
        caption(
            ui,
            pos2(x, rect.bottom() - 2.0),
            egui::Align2::CENTER_BOTTOM,
            name,
        );
    }
    if let Some(bands) = bands.filter(|b| !b.is_empty()) {
        let w = plot.width() / bands.len() as f32;
        let p = ui.painter_at(rect);
        for (i, &db) in bands.iter().enumerate() {
            let x = plot.left() + i as f32 * w;
            let top = y(db);
            if top < plot.bottom() {
                let bar = Rect::from_min_max(pos2(x + 0.5, top), pos2(x + w - 0.5, plot.bottom()));
                p.rect_filled(bar, 0.0, theme::mix(theme::CANVAS, color, 0.7));
            }
            if let Some(&peak) = peaks.and_then(|p| p.get(i)) {
                let py = y(peak);
                if py < plot.bottom() {
                    p.line_segment(
                        [pos2(x + 0.5, py), pos2(x + w - 0.5, py)],
                        Stroke::new(1.5, theme::TEXT),
                    );
                }
            }
        }
    }
    let text = format!("{label} spectrum");
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Canvas, true, &text));
    r
}

/// Vectorscope points, correlation and left/right RMS levels of a stereo view.
pub(crate) type StereoData<'a> = (&'a [[f32; 2]], f32, [f32; 2]);

/// A vectorscope (mono is a vertical line, wide spreads sideways), with a correlation bar
/// under it and the left and right levels beside.
pub(crate) fn stereo(
    ui: &mut Ui,
    data: Option<StereoData<'_>>,
    color: Color32,
    label: &str,
) -> Response {
    let (rect, r) = frame(ui, 120.0);
    let side = (rect.height() - 22.0).min(rect.width() - 70.0);
    let scope = Rect::from_center_size(
        pos2(rect.center().x, rect.top() + 4.0 + side / 2.0),
        Vec2::splat(side),
    );
    let c = scope.center();
    // the diamond where a full-scale signal stays, and the L, R and M/S axes
    let h = side / 2.0;
    let diamond = [
        c + Vec2::new(0.0, -h),
        c + Vec2::new(h, 0.0),
        c + Vec2::new(0.0, h),
        c + Vec2::new(-h, 0.0),
        c + Vec2::new(0.0, -h),
    ];
    ui.painter().add(egui::Shape::line(
        diamond.to_vec(),
        Stroke::new(1.0, theme::LINE),
    ));
    guide(ui, c - Vec2::new(0.0, h), c + Vec2::new(0.0, h));
    guide(ui, c - Vec2::new(h, 0.0), c + Vec2::new(h, 0.0));
    caption(
        ui,
        c + Vec2::new(-h * 0.55, -h * 0.55),
        egui::Align2::CENTER_CENTER,
        "L",
    );
    caption(
        ui,
        c + Vec2::new(h * 0.55, -h * 0.55),
        egui::Align2::CENTER_CENTER,
        "R",
    );
    let bar = Rect::from_min_max(
        pos2(rect.left() + 8.0, rect.bottom() - 12.0),
        pos2(rect.right() - 8.0, rect.bottom() - 6.0),
    );
    ui.painter().rect_filled(bar, 2.0, theme::LED_OFF);
    caption(ui, bar.left_top(), egui::Align2::LEFT_BOTTOM, "−1");
    caption(ui, bar.right_top(), egui::Align2::RIGHT_BOTTOM, "+1");
    if let Some((points, correlation, rms)) = data {
        let p = ui.painter_at(scope.expand(2.0));
        for pt in points {
            // side across, mid up, scaled so a full-scale mono signal reaches the top
            let at = c + Vec2::new(pt[0], -pt[1]) * (h / std::f32::consts::SQRT_2);
            p.circle_filled(at, 1.2, color.gamma_multiply(0.8));
        }
        let x = bar.center().x + correlation.clamp(-1.0, 1.0) * bar.width() / 2.0;
        let mark = if correlation < 0.0 {
            theme::LIVE
        } else {
            theme::OK
        };
        ui.painter().rect_filled(
            Rect::from_min_max(
                pos2(x.min(bar.center().x), bar.top()),
                pos2(x.max(bar.center().x), bar.bottom()),
            ),
            2.0,
            mark,
        );
        for (k, db) in rms.iter().enumerate() {
            let text = if *db > -119.0 {
                format!("{}\n{db:.0} dB", ["L", "R"][k])
            } else {
                format!("{}\n—", ["L", "R"][k])
            };
            let (at, align) = if k == 0 {
                (
                    pos2(rect.left() + 6.0, rect.top() + 8.0),
                    egui::Align2::LEFT_TOP,
                )
            } else {
                (
                    pos2(rect.right() - 6.0, rect.top() + 8.0),
                    egui::Align2::RIGHT_TOP,
                )
            };
            ui.painter()
                .text(at, align, text, FontId::monospace(10.0), theme::TEXT);
        }
    }
    let text = match data {
        Some((_, corr, _)) => format!("{label} stereo, correlation {corr:+.2}"),
        None => format!("{label} stereo"),
    };
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Canvas, true, &text));
    r.on_hover_text(
        "Vectorscope: a mono signal is a vertical line; wider sound spreads sideways. \
         The bar is the correlation: right of the middle is in phase, left of it cancels in mono",
    )
}
