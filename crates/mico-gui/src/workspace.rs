//! Drag and resize Workspace sections directly. Nearby sections make room for the drop.

use std::path::PathBuf;

use egui::{Color32, Id, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use crate::app::MicoApp;
use crate::desktop::{COLUMNS, Cell, Desktop, Layout, MAX_ROWS, Placement, ROWS, SectionId};
use crate::{icons::Icon, theme};

/// Space between sections, in points.
pub const GAP: f32 = 8.0;
/// Below this Workspace width the sections stack in reading order.
pub const STACK_BELOW: f32 = 820.0;
/// Height of a section header.
const HEADER_H: f32 = 36.0;
const ROW_PITCH: f32 = 38.0;

/// Workspace state kept by the window.
#[derive(Debug, Default)]
pub struct WorkspaceState {
    pub desktop: Desktop,
    /// Where the layout is saved; `None` keeps it in memory (tests, previews).
    pub path: Option<PathBuf>,
    /// The section selected for keyboard placement.
    pub focus: Option<SectionId>,
    /// Whether the last frame stacked the sections (window too narrow for the grid).
    pub stacked: bool,
    drag: Option<Drag>,
    /// The daemon has told us its effects at least once (plugin sections can be synced).
    pub(crate) fx_known: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DragMode {
    Move,
    Resize { right: bool, bottom: bool },
}

#[derive(Debug, Clone)]
struct Drag {
    section: SectionId,
    mode: DragMode,
    origin: Cell,
    target: Cell,
    swap: bool,
    press: Pos2,
}

/// Pixel geometry of the grid inside the Workspace area.
#[derive(Debug, Clone, Copy)]
pub struct Grid {
    area: Rect,
    cell: Vec2,
}

impl Grid {
    pub fn new(area: Rect, row_pitch: f32) -> Self {
        Self {
            area,
            cell: Vec2::new((area.width() + GAP) / COLUMNS as f32, row_pitch),
        }
    }

    pub fn rect(&self, c: Cell) -> Rect {
        let min = self.area.min + Vec2::new(c.x as f32 * self.cell.x, c.y as f32 * self.cell.y);
        Rect::from_min_size(
            min,
            Vec2::new(
                c.w as f32 * self.cell.x - GAP,
                c.h as f32 * self.cell.y - GAP,
            ),
        )
    }
}

/// Whether `cell` is inside the grid and overlaps no other visible section.
pub fn fits(layout: &Layout, id: &SectionId, cell: Cell) -> bool {
    cell == cell.clamped() && blocker(layout, id, cell).is_none()
}

/// The visible section `cell` would overlap, if any.
pub fn blocker<'a>(layout: &'a Layout, id: &SectionId, cell: Cell) -> Option<&'a SectionId> {
    layout
        .sections
        .iter()
        .find(|p| !p.hidden && &p.section != id && p.cell.overlaps(&cell))
        .map(|p| &p.section)
}

fn reflow(
    layout: &Layout,
    id: &SectionId,
    target: Cell,
    swap: bool,
    min_of: impl Fn(&SectionId) -> (u16, u16),
) -> Option<Layout> {
    let original = layout.get(id)?.cell;
    let mut next = layout.clone();
    if swap
        && let Some(other) = layout
            .sections
            .iter()
            .find(|p| !p.hidden && &p.section != id && p.cell == target)
        && {
            let (wa, ha) = min_of(id);
            let (wb, hb) = min_of(&other.section);
            target.w >= wa && target.h >= ha && original.w >= wb && original.h >= hb
        }
    {
        for p in &mut next.sections {
            if &p.section == id {
                p.cell = target;
            } else if p.section == other.section {
                p.cell = original;
            }
        }
        return Some(next);
    }
    let mut order: Vec<_> = next
        .sections
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.hidden && &p.section != id)
        .map(|(index, p)| (p.cell.y, p.cell.x, index))
        .collect();
    order.sort_unstable();
    let mut occupied = vec![target];
    for (_, _, index) in order {
        let p = &mut next.sections[index];
        while let Some(bottom) = occupied
            .iter()
            .filter(|c| c.overlaps(&p.cell))
            .map(|c| c.y + c.h)
            .max()
        {
            if bottom > MAX_ROWS - p.cell.h {
                return None;
            }
            p.cell.y = bottom;
        }
        occupied.push(p.cell);
    }
    next.sections.iter_mut().find(|p| &p.section == id)?.cell = target;
    Some(next)
}

/// least `min` big.
pub fn nudge(c: Cell, dx: i32, dy: i32, resize: bool, min: (u16, u16)) -> Cell {
    let clamp = |v: i32, lo: u16, hi: u16| v.clamp(lo as i32, hi.max(lo) as i32) as u16;
    if resize {
        Cell {
            w: clamp(c.w as i32 + dx, min.0, COLUMNS - c.x),
            h: clamp(c.h as i32 + dy, min.1, MAX_ROWS - c.y),
            ..c
        }
    } else {
        Cell {
            x: clamp(c.x as i32 + dx, 0, COLUMNS - c.w),
            y: clamp(c.y as i32 + dy, 0, MAX_ROWS - c.h),
            ..c
        }
    }
}

/// Makes room for a new `need`-sized section (columns, rows) by taking rows from the bottom of
/// a section that can spare them. Plugin sections stay together: a section that already has a
/// plugin section right below it gives first; otherwise the one with the most rows to spare
/// (Microphone wins ties). Returns the freed cell, already removed from the donor.
fn carve(
    layout: &mut Layout,
    need: (u16, u16),
    min_of: impl Fn(&SectionId) -> (u16, u16),
) -> Option<Cell> {
    let above_plugin = |c: &Cell| {
        layout.sections.iter().any(|p| {
            !p.hidden
                && matches!(p.section, SectionId::Plugin(_))
                && p.cell.x == c.x
                && p.cell.w == c.w
                && p.cell.y == c.y + c.h
        })
    };
    let mut order: Vec<(usize, bool, u16)> = layout
        .sections
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.hidden && p.cell.w >= need.0)
        .map(|(i, p)| {
            let spare = p.cell.h.saturating_sub(min_of(&p.section).1);
            (i, above_plugin(&p.cell), spare)
        })
        .filter(|&(_, _, spare)| spare >= need.1)
        .collect();
    order.sort_by_key(|&(i, above, spare)| {
        let p = &layout.sections[i];
        (
            !above,
            std::cmp::Reverse(spare),
            p.section != SectionId::Microphone,
            p.cell.y,
            p.cell.x,
        )
    });
    let &(i, _, _) = order.first()?;
    let p = &mut layout.sections[i];
    p.cell.h -= need.1;
    Some(Cell::new(p.cell.x, p.cell.y + p.cell.h, p.cell.w, need.1))
}

impl MicoApp {
    /// Saves the layout (when it has a file) after a change.
    pub(crate) fn layout_changed(&mut self) {
        if let Some(path) = &self.ws.path
            && let Err(e) = self.ws.desktop.save(path)
        {
            let msg = format!("Could not save the layout: {e}");
            self.toast(msg);
        }
    }

    pub fn layout(&self) -> &Layout {
        &self.ws.desktop.workspace
    }

    fn min_of(&self, id: &SectionId) -> (u16, u16) {
        self.sections.spec(id).map_or((1, 1), |s| s.min)
    }

    /// Back to the default arrangement (plugin sections are placed again).
    pub fn reset_layout(&mut self) {
        self.ws.desktop.workspace = Layout::default();
        self.ws.focus = None;
        self.ws.drag = None;
        self.sync_plugin_sections(true);
        self.layout_changed();
    }

    /// Hides a section (layout only: a hidden plugin keeps running).
    pub fn hide_section(&mut self, id: &SectionId) {
        if let Some(p) = self
            .ws
            .desktop
            .workspace
            .sections
            .iter_mut()
            .find(|p| &p.section == id)
        {
            p.hidden = true;
            if self.ws.focus.as_ref() == Some(id) {
                self.ws.focus = None;
            }
            self.layout_changed();
        }
    }

    /// Shows a hidden section where it was, or in the first free spot.
    pub fn show_section(&mut self, id: &SectionId) {
        let min = self.min_of(id);
        let layout = &self.ws.desktop.workspace;
        let Some(cell) = layout.get(id).map(|p| p.cell) else {
            return;
        };
        let spot = if fits(layout, id, cell) {
            Some(cell)
        } else {
            layout
                .free_spot(cell.w, cell.h)
                .or_else(|| layout.free_spot(min.0, min.1))
        };
        let Some(spot) = spot else {
            let title = self.section_title(id);
            self.toast(format!(
                "No room for {title}: resize a section, then show it again"
            ));
            return;
        };
        if let Some(p) = self
            .ws
            .desktop
            .workspace
            .sections
            .iter_mut()
            .find(|p| &p.section == id)
        {
            p.cell = spot;
            p.hidden = false;
        }
        self.layout_changed();
    }

    /// Keeps one section per effect and saves changes unless `quiet` is set.
    pub(crate) fn sync_plugin_sections(&mut self, quiet: bool) {
        if !self.ws.fx_known {
            return;
        }
        let ids: Vec<String> = self.fx.effects.iter().map(|e| e.id.clone()).collect();
        let mut changed = false;
        let layout = &mut self.ws.desktop.workspace;
        layout.sections.retain(|p| {
            let keep = !matches!(&p.section, SectionId::Plugin(id) if !ids.contains(id));
            changed |= !keep;
            keep
        });
        let spec = self
            .sections
            .spec(&SectionId::Plugin(String::new()))
            .expect("plugin template");
        let size = spec.size;
        let sections = &self.sections;
        let missing: Vec<_> = ids
            .into_iter()
            .map(SectionId::Plugin)
            .filter(|id| layout.get(id).is_none())
            .collect();
        let mut slots = Vec::new();
        // Reserve the slots first so newly discovered effects follow chain order even
        // when their sections are placed in different columns.
        for section in &missing {
            let free = layout.free_spot(size.0, size.1);
            let spot = free
                .filter(|cell| cell.y + cell.h <= layout.rows())
                .or_else(|| {
                    carve(layout, size, |id| {
                        sections.spec(id).map_or((1, 1), |spec| spec.min)
                    })
                })
                .or(free);
            if let Some(cell) = spot {
                slots.push(cell);
                layout.sections.push(Placement {
                    section: section.clone(),
                    cell,
                    hidden: false,
                });
                changed = true;
            }
        }
        slots.sort_by_key(|cell| (cell.y, cell.x));
        let first_new = layout.sections.len() - slots.len();
        for (section, cell) in layout.sections[first_new..].iter_mut().zip(slots) {
            section.cell = cell;
        }
        if changed && !quiet {
            self.layout_changed();
        }
    }

    /// The header title: plugin sections use the effect's name, numbered when the same plugin
    /// is on the mic path more than once.
    pub fn section_title(&self, id: &SectionId) -> String {
        match id {
            SectionId::Plugin(effect) => {
                let Some(e) = self.fx.effects.iter().find(|e| &e.id == effect) else {
                    return "Plugin".into();
                };
                let same: Vec<&str> = self
                    .fx
                    .effects
                    .iter()
                    .filter(|x| x.plugin == e.plugin)
                    .map(|x| x.id.as_str())
                    .collect();
                match same.iter().position(|x| *x == effect) {
                    Some(n) if same.len() > 1 && n > 0 => format!("{} {}", e.name, n + 1),
                    _ => e.name.clone(),
                }
            }
            other => self
                .sections
                .spec(other)
                .map_or_else(|| other.key(), |s| s.title.clone()),
        }
    }

    /// Draws the Workspace view.
    pub(crate) fn workspace(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap();
        self.ws.stacked = area.width() < STACK_BELOW;
        if self.ws.stacked {
            self.stacked_sections(ui);
            return;
        }
        if ui.input(|input| input.key_pressed(Key::Escape)) {
            self.ws.drag = None;
        }
        let rendered = self.layout().clone();
        let pitch = ROW_PITCH.max((area.height() + GAP) / f32::from(ROWS));
        egui::ScrollArea::vertical()
            .id_salt("workspace-grid")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let dragging = self.ws.drag.is_some();
                let rows = if dragging {
                    rendered.rows().saturating_add(6).min(MAX_ROWS)
                } else {
                    rendered.rows()
                };
                let size = Vec2::new(ui.available_width(), f32::from(rows) * pitch - GAP);
                let (area, _) = ui.allocate_exact_size(size, Sense::hover());
                let grid = Grid::new(area, pitch);
                if dragging && let Some(pointer) = ui.input(|input| input.pointer.interact_pos()) {
                    let clip = ui.clip_rect();
                    let edge = 32.0;
                    if pointer.x >= clip.left() && pointer.x <= clip.right() {
                        let delta = if pointer.y < clip.top() + edge {
                            (clip.top() + edge - pointer.y).clamp(0.0, 18.0)
                        } else {
                            -(pointer.y - clip.bottom() + edge).clamp(0.0, 18.0)
                        };
                        if delta != 0.0 {
                            ui.scroll_with_delta_animation(
                                Vec2::new(0.0, delta),
                                egui::style::ScrollAnimation::none(),
                            );
                            ui.ctx().request_repaint();
                        }
                    }
                }
                for p in rendered.reading_order() {
                    if self.sections.spec(&p.section).is_none() {
                        continue;
                    }
                    let rect = grid.rect(p.cell);
                    if self.detached(&p.section) {
                        ui.painter().rect_filled(rect, 8.0, theme::CARD);
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            format!("{} · open in window", self.section_title(&p.section)),
                            egui::FontId::proportional(12.0),
                            theme::DIM,
                        );
                        continue;
                    }
                    self.section_frame(ui, &p.section, Some((&grid, &rendered, p, rect)));
                    self.resize_handles(ui, &grid, &rendered, p, rect);
                }
                self.arrange_preview(ui, &grid);
            });
    }

    fn stacked_sections(&mut self, ui: &mut Ui) {
        self.ws.drag = None;
        egui::ScrollArea::vertical()
            .id_salt("stacked")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let order: Vec<_> = self
                    .layout()
                    .reading_order()
                    .into_iter()
                    .filter(|p| !self.detached(&p.section))
                    .map(|p| p.section.clone())
                    .collect();
                for id in order {
                    self.section_frame(ui, &id, None);
                    ui.add_space(GAP - ui.spacing().item_spacing.y);
                }
            });
    }

    fn reorder_section(&mut self, source: &SectionId, target: &SectionId) {
        if source == target {
            return;
        }
        let mut next = self.layout().clone();
        let mut order: Vec<_> = next
            .reading_order()
            .into_iter()
            .map(|p| p.section.clone())
            .collect();
        let Some(from) = order.iter().position(|id| id == source) else {
            return;
        };
        let Some(to) = order.iter().position(|id| id == target) else {
            return;
        };
        order.remove(from);
        order.insert(to, source.clone());
        let mut occupied = Vec::<Cell>::new();
        let mut start = 0;
        for id in order {
            let p = next
                .sections
                .iter_mut()
                .find(|p| p.section == id)
                .expect("visible section");
            let mut candidates = start..u32::from(MAX_ROWS - p.cell.h + 1) * u32::from(COLUMNS);
            let Some((index, cell)) = candidates.find_map(|index| {
                let x = (index % u32::from(COLUMNS)) as u16;
                let y = (index / u32::from(COLUMNS)) as u16;
                let cell = Cell::new(x, y, p.cell.w, p.cell.h);
                (x + cell.w <= COLUMNS && !occupied.iter().any(|c| c.overlaps(&cell)))
                    .then_some((index, cell))
            }) else {
                return;
            };
            occupied.push(cell);
            p.cell = cell;
            start = index + 1;
        }
        self.ws.desktop.workspace = next;
        self.layout_changed();
    }

    fn detached(&self, id: &SectionId) -> bool {
        matches!(id, SectionId::Plugin(id) if self.fx.inspectors.contains(id))
    }

    /// A section's card: header (title, badges, actions) and its body. With a rect it fills it
    /// and scrolls inside; without (stacked), it takes the height it needs.
    fn section_frame(
        &mut self,
        ui: &mut Ui,
        id: &SectionId,
        placement: Option<(&Grid, &Layout, &Placement, Rect)>,
    ) {
        let Some(spec) = self.sections.spec(id).cloned() else {
            return;
        };
        let title = self.section_title(id);
        let focused = self
            .ws
            .drag
            .as_ref()
            .is_some_and(|drag| &drag.section == id);
        let stroke = if focused {
            Stroke::new(1.5, theme::ACCENT)
        } else {
            Stroke::new(1.0, theme::LINE)
        };
        let frame = egui::Frame::new()
            .fill(theme::CARD)
            .stroke(stroke)
            .corner_radius(8)
            .inner_margin(egui::Margin {
                left: 10,
                right: 10,
                top: 5,
                bottom: 8,
            });
        let mut body = |ui: &mut Ui| {
            let header = self.section_header(ui, id, &title, placement.is_some());
            ui.separator();
            if let Some((grid, rendered, p, _)) = placement {
                self.section_gesture(&header, grid, rendered, p, DragMode::Move);
                if header.clicked() {
                    header.request_focus();
                }
                if header.has_focus() {
                    ui.memory_mut(|m| {
                        m.set_focus_lock_filter(
                            header.id,
                            egui::EventFilter {
                                horizontal_arrows: true,
                                vertical_arrows: true,
                                ..Default::default()
                            },
                        )
                    });
                    self.arrange_keys(ui, id);
                }
            }
            match placement {
                Some(_) => {
                    egui::ScrollArea::vertical()
                        .id_salt(("section-body", id.key()))
                        .auto_shrink([false, false])
                        .show(ui, |ui| (spec.draw)(self, ui, id));
                }
                None => {
                    header.dnd_set_drag_payload(id.clone());
                    if header.dnd_hover_payload::<SectionId>().is_some() {
                        ui.painter().line_segment(
                            [header.rect.left_bottom(), header.rect.right_bottom()],
                            Stroke::new(2.0, theme::ACCENT),
                        );
                    }
                    if let Some(source) = header.dnd_release_payload::<SectionId>() {
                        self.reorder_section(&source, id);
                    }
                    (spec.draw)(self, ui, id);
                }
            }
        };
        match placement {
            Some((_, _, _, rect)) => {
                let builder = egui::UiBuilder::new()
                    .id_salt(("section", id.key()))
                    .max_rect(rect);
                ui.scope_builder(builder, |ui| {
                    ui.set_clip_rect(rect.expand(1.0).intersect(ui.clip_rect()));
                    frame.show(ui, |ui| {
                        ui.set_min_size(ui.available_size());
                        ui.set_max_size(ui.available_size());
                        body(ui);
                    });
                });
            }
            None => {
                ui.push_id(("section", id.key()), |ui| {
                    frame.show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        body(ui);
                    });
                });
            }
        }
    }

    fn section_header(
        &mut self,
        ui: &mut Ui,
        id: &SectionId,
        title: &str,
        draggable: bool,
    ) -> egui::Response {
        let effect = match id {
            SectionId::Plugin(e) => self.fx.effects.iter().find(|x| &x.id == e).cloned(),
            _ => None,
        };
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), HEADER_H - 8.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_width(ui.available_width());
                let image = Icon::Grip.image(ui, theme::DIM, 14.0);
                let grip =
                    egui::Button::image_and_text(image, RichText::new(title).size(13.0).strong())
                        .truncate()
                        .frame(false)
                        .sense(Sense::click_and_drag());
                let width = (ui.available_width()
                    - if effect.as_ref().is_some_and(|e| !e.enabled) {
                        110.0
                    } else {
                        36.0
                    })
                .max(24.0);
                let header = ui
                    .add_sized(
                        Vec2::new(width.min(title.chars().count() as f32 * 8.0 + 28.0), 28.0),
                        grip,
                    )
                    .on_hover_cursor(egui::CursorIcon::Grab)
                    .on_hover_text(if draggable {
                        "Drag to move · Arrow keys move · Shift+arrows resize"
                    } else {
                        "Drag onto another section header to reorder"
                    });
                if let Some(e) = &effect
                    && !e.enabled
                {
                    ui.label(
                        RichText::new("BYPASSED")
                            .size(10.0)
                            .strong()
                            .extra_letter_spacing(1.0)
                            .color(theme::WARN),
                    )
                    .on_hover_text(
                        "Your mic passes through this plugin unchanged. Turn it on again from \
                         the section's actions.",
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let b = Icon::More.button(ui, &format!("{title} actions"));
                    egui::Popup::menu(&b).show(|ui| {
                        ui.set_min_width(170.0);
                        let order = self.layout().reading_order();
                        let index = order.iter().position(|p| &p.section == id);
                        let earlier = index
                            .and_then(|i| i.checked_sub(1))
                            .map(|i| order[i].section.clone());
                        let later = index
                            .and_then(|i| order.get(i + 1))
                            .map(|p| p.section.clone());
                        for (label, target) in [("Move earlier", earlier), ("Move later", later)] {
                            if ui
                                .add_enabled(target.is_some(), egui::Button::new(label))
                                .clicked()
                                && let Some(target) = target
                            {
                                self.reorder_section(id, &target);
                                ui.close();
                            }
                        }
                        ui.separator();
                        if let Some(e) = &effect {
                            if ui
                                .button("Open in window")
                                .on_hover_text("Show this plugin's controls in their own window")
                                .clicked()
                            {
                                self.fx.inspectors.insert(e.id.clone());
                                ui.close();
                            }
                            let bypass = if e.enabled {
                                "Bypass plugin"
                            } else {
                                "Turn plugin on"
                            };
                            if ui
                                .button(bypass)
                                .on_hover_text(
                                    "Your mic passes through this plugin unchanged while it is \
                                     bypassed",
                                )
                                .clicked()
                            {
                                self.set_effect_enabled(&e.id, !e.enabled);
                                ui.close();
                            }
                        }
                        if ui
                            .button("Hide section")
                            .on_hover_text(
                                "Hide it from the Workspace (it keeps working). Show it again \
                                 from Add section.",
                            )
                            .clicked()
                        {
                            self.hide_section(id);
                            ui.close();
                        }
                        if let Some(e) = &effect {
                            ui.separator();
                            if ui
                                .button(RichText::new("Remove plugin").color(theme::LIVE))
                                .on_hover_text("Take this plugin off your microphone")
                                .clicked()
                            {
                                self.remove_effect(&e.id);
                                ui.close();
                            }
                        }
                    });
                });
                header
            },
        )
        .inner
    }

    fn resize_handles(
        &mut self,
        ui: &mut Ui,
        grid: &Grid,
        rendered: &Layout,
        p: &Placement,
        rect: Rect,
    ) {
        let key = p.section.key();
        let corner = Rect::from_min_size(rect.max - Vec2::splat(18.0), Vec2::splat(20.0));
        let right = Rect::from_min_max(
            Pos2::new(rect.right() - 6.0, rect.top() + HEADER_H),
            Pos2::new(rect.right() + 4.0, rect.bottom() - 18.0),
        );
        let bottom = Rect::from_min_max(
            Pos2::new(rect.left() + 6.0, rect.bottom() - 6.0),
            Pos2::new(rect.right() - 18.0, rect.bottom() + 4.0),
        );
        let handles = [
            (
                right,
                DragMode::Resize {
                    right: true,
                    bottom: false,
                },
                egui::CursorIcon::ResizeHorizontal,
                "right",
            ),
            (
                bottom,
                DragMode::Resize {
                    right: false,
                    bottom: true,
                },
                egui::CursorIcon::ResizeVertical,
                "bottom",
            ),
            (
                corner,
                DragMode::Resize {
                    right: true,
                    bottom: true,
                },
                egui::CursorIcon::ResizeNwSe,
                "corner",
            ),
        ];
        // corner grip
        let painter = ui.painter();
        for i in 0..3 {
            let o = 4.0 + i as f32 * 4.0;
            painter.line_segment(
                [
                    Pos2::new(rect.right() - o, rect.bottom() - 3.0),
                    Pos2::new(rect.right() - 3.0, rect.bottom() - o),
                ],
                Stroke::new(1.0, theme::DIM),
            );
        }
        for (r, mode, cursor, name) in handles {
            let resp = ui
                .interact(
                    r,
                    Id::unique(("arrange", &key, name)),
                    Sense::click_and_drag(),
                )
                .on_hover_cursor(cursor);
            self.section_gesture(&resp, grid, rendered, p, mode);
        }
    }

    fn section_gesture(
        &mut self,
        resp: &egui::Response,
        grid: &Grid,
        rendered: &Layout,
        p: &Placement,
        mode: DragMode,
    ) {
        if resp.clicked() || resp.drag_started() || resp.gained_focus() {
            self.ws.focus = Some(p.section.clone());
        }
        if resp.drag_started() {
            let origin = self.layout().get(&p.section).map_or(p.cell, |p| p.cell);
            self.ws.drag = Some(Drag {
                section: p.section.clone(),
                mode,
                origin,
                target: origin,
                swap: false,
                press: resp
                    .ctx
                    .input(|input| input.pointer.press_origin())
                    .unwrap_or(grid.rect(origin).min)
                    - grid.area.min.to_vec2(),
            });
        }
        let min = self.min_of(&p.section);
        let specs = &self.sections;
        let Some(drag) = self.ws.drag.as_mut() else {
            return;
        };
        if drag.section != p.section || drag.mode != mode {
            return;
        }
        if (resp.dragged() || resp.drag_stopped())
            && let Some(pointer) = resp.ctx.input(|input| input.pointer.interact_pos())
        {
            let delta = pointer - grid.area.min.to_vec2() - drag.press;
            let dx = (delta.x / grid.cell.x).round() as i32;
            let dy = (delta.y / grid.cell.y).round() as i32;
            drag.swap = false;
            drag.target = match mode {
                DragMode::Move => {
                    resp.ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                    let slot = rendered.reading_order().into_iter().find(|other| {
                        let r = grid.rect(other.cell);
                        other.section != p.section
                            && r.contains(pointer)
                            && pointer.y < r.top() + HEADER_H + 8.0
                    });
                    if let Some(other) = slot
                        && other.cell.w >= min.0
                        && other.cell.h >= min.1
                        && specs.spec(&other.section).is_some_and(|spec| {
                            drag.origin.w >= spec.min.0 && drag.origin.h >= spec.min.1
                        })
                    {
                        drag.swap = true;
                        other.cell
                    } else {
                        nudge(drag.origin, dx, dy, false, min)
                    }
                }
                DragMode::Resize { right, bottom } => nudge(
                    drag.origin,
                    if right { dx } else { 0 },
                    if bottom { dy } else { 0 },
                    true,
                    min,
                ),
            };
        }
        if resp.drag_stopped() {
            let drag = self.ws.drag.take().expect("dragging");
            self.try_place(&drag.section, drag.target, drag.swap);
        }
    }

    /// Moves or resizes a section and reflows its neighbors before saving.
    fn try_place(&mut self, id: &SectionId, cell: Cell, swap: bool) -> bool {
        let layout = &self.ws.desktop.workspace;
        let Some(cur) = layout.get(id).map(|p| p.cell) else {
            return false;
        };
        if cur == cell {
            return false;
        }
        let (w, h) = self.min_of(id);
        if cell.w < w || cell.h < h {
            return false;
        }
        let Some(next) = reflow(layout, id, cell, swap, |id| self.min_of(id)) else {
            self.toast("That section needs more room at this size");
            return false;
        };
        self.ws.desktop.workspace = next;
        self.layout_changed();
        true
    }

    fn arrange_keys(&mut self, ui: &mut Ui, id: &SectionId) {
        let Some(cur) = self.layout().get(id).map(|p| p.cell) else {
            return;
        };
        let mut step = None;
        ui.input_mut(|i| {
            for (key, dx, dy) in [
                (Key::ArrowLeft, -1, 0),
                (Key::ArrowRight, 1, 0),
                (Key::ArrowUp, 0, -1),
                (Key::ArrowDown, 0, 1),
            ] {
                if i.consume_key(Modifiers::SHIFT, key) {
                    step = Some((dx, dy, true));
                } else if i.consume_key(Modifiers::NONE, key) {
                    step = Some((dx, dy, false));
                }
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                step = None;
                self.ws.drag = None;
            }
        });
        if let Some((dx, dy, resize)) = step {
            let min = self.min_of(id);
            let mut target = nudge(cur, dx, dy, resize, min);
            if !resize
                && let Some(other) = blocker(self.layout(), id, target)
                && let Some(p) = self.layout().get(other)
            {
                target = p.cell;
            }
            self.try_place(id, target, !resize);
        }
    }

    fn arrange_preview(&mut self, ui: &mut Ui, grid: &Grid) {
        let Some(drag) = &self.ws.drag else {
            return;
        };
        let (w, h) = self.min_of(&drag.section);
        let next = (drag.target.w >= w && drag.target.h >= h)
            .then(|| {
                reflow(self.layout(), &drag.section, drag.target, drag.swap, |id| {
                    self.min_of(id)
                })
            })
            .flatten();
        let ok = next.is_some();
        let color = if ok { theme::ACCENT } else { theme::LIVE };
        let r = grid.rect(drag.target);
        let painter = ui
            .ctx()
            .layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                Id::unique("arrange-preview"),
            ))
            .with_clip_rect(ui.clip_rect());
        let clip = ui.clip_rect().intersect(grid.area);
        for column in 0..=COLUMNS {
            let x = grid.area.left() + f32::from(column) * grid.cell.x;
            painter.vline(
                x,
                clip.y_range(),
                Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.19)),
            );
        }
        let first_row = ((clip.top() - grid.area.top()) / grid.cell.y).floor() as u16;
        let end_row = ((clip.bottom() - grid.area.top()) / grid.cell.y).ceil() as u16;
        for row in first_row..=end_row {
            let y = grid.area.top() + f32::from(row) * grid.cell.y;
            painter.hline(
                clip.x_range(),
                y,
                Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.19)),
            );
        }
        painter.rect(
            r,
            8.0,
            color.gamma_multiply(0.14),
            Stroke::new(2.0, color),
            egui::StrokeKind::Inside,
        );
        if let Some(next) = next {
            for p in next
                .sections
                .iter()
                .filter(|p| !p.hidden && p.section != drag.section)
            {
                if self
                    .layout()
                    .get(&p.section)
                    .is_some_and(|before| before.cell != p.cell)
                {
                    painter.rect_stroke(
                        grid.rect(p.cell),
                        8.0,
                        Stroke::new(1.0, theme::ACCENT),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }
        let c = drag.target;
        let text = if ok {
            format!("{} × {}", c.w, c.h)
        } else {
            "Needs more room".to_string()
        };
        painter.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(14.0),
            Color32::WHITE,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nudging_stays_inside_the_grid_and_above_the_minimum() {
        let c = Cell::new(0, 0, 5, 11);
        assert_eq!(nudge(c, -1, 0, false, (4, 5)), c);
        assert_eq!(nudge(c, 1, 0, false, (4, 5)), Cell::new(1, 0, 5, 11));
        assert_eq!(nudge(c, -1, 0, true, (4, 5)), Cell::new(0, 0, 4, 11));
        assert_eq!(nudge(c, -2, 0, true, (4, 5)), Cell::new(0, 0, 4, 11));
        assert_eq!(nudge(c, 0, 20, true, (4, 5)), Cell::new(0, 0, 5, 31));
        assert_eq!(nudge(c, 0, 20, false, (4, 5)), Cell::new(0, 20, 5, 11));
    }

    #[test]
    fn collisions_are_refused() {
        let l = Layout::default();
        assert!(!fits(&l, &SectionId::Microphone, Cell::new(1, 0, 5, 7)));
        assert_eq!(
            blocker(&l, &SectionId::Microphone, Cell::new(1, 0, 5, 7)),
            Some(&SectionId::Soundboard)
        );
        assert!(fits(&l, &SectionId::Microphone, Cell::new(0, 0, 4, 7)));
    }

    #[test]
    fn reflow_preserves_sizes_and_pushes_collisions_in_order() {
        let layout = Layout::default();
        let id = SectionId::Microphone;
        let target = Cell::new(0, 0, 5, 10);
        let draft = reflow(&layout, &id, target, false, |_| (1, 1)).unwrap();
        assert_eq!(draft.get(&id).unwrap().cell, target);
        assert_eq!(
            draft.get(&SectionId::Output).unwrap().cell,
            Cell::new(0, 10, 5, 11)
        );
        assert_eq!(
            draft.get(&SectionId::Soundboard),
            layout.get(&SectionId::Soundboard)
        );
        assert_eq!(draft.rows(), 21);
    }
}
