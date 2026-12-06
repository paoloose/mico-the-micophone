//! Drag and resize Workspace sections directly. Nearby sections make room for the drop.

use std::path::PathBuf;

use egui::{Color32, Id, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use crate::app::MicoApp;
use crate::desktop::{COLUMNS, Cell, Desktop, Layout, Placement, ROWS, SectionId};
use crate::theme;

/// Space between sections, in points.
pub const GAP: f32 = 10.0;
/// Below this Workspace width the sections stack in reading order.
pub const STACK_BELOW: f32 = 820.0;
/// Height of a section header.
const HEADER_H: f32 = 34.0;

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
}

/// Pixel geometry of the grid inside the Workspace area.
#[derive(Debug, Clone, Copy)]
pub struct Grid {
    area: Rect,
    cell: Vec2,
}

impl Grid {
    pub fn new(area: Rect) -> Self {
        Self {
            area,
            cell: Vec2::new(
                (area.width() + GAP) / COLUMNS as f32,
                (area.height() + GAP) / ROWS as f32,
            ),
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
    let mut displaced = Vec::new();
    for (i, p) in next.sections.iter_mut().enumerate() {
        if &p.section == id {
            p.cell = target;
            p.hidden = false;
        } else if !p.hidden && p.cell.overlaps(&target) {
            p.hidden = true;
            displaced.push(i);
        }
    }
    displaced.sort_by_key(|&i| {
        let (w, h) = min_of(&next.sections[i].section);
        std::cmp::Reverse(w * h)
    });
    for i in displaced {
        let p = &next.sections[i];
        let (min_w, min_h) = min_of(&p.section);
        let mut best = None;
        for w in min_w..=p.cell.w.max(min_w) {
            for h in min_h..=p.cell.h.max(min_h) {
                for y in 0..=ROWS - h {
                    for x in 0..=COLUMNS - w {
                        let cell = Cell::new(x, y, w, h);
                        let distance = p.cell.x.abs_diff(x) + p.cell.y.abs_diff(y);
                        let area = w * h;
                        let score = distance * 4 + (p.cell.w * p.cell.h).saturating_sub(area);
                        if best.is_none_or(|(key, _)| (score, distance) < key)
                            && fits(&next, &p.section, cell)
                        {
                            best = Some(((score, distance), cell));
                        }
                    }
                }
            }
        }
        next.sections[i].cell = best?.1;
        next.sections[i].hidden = false;
    }
    Some(next)
}

fn fill_vacancy(layout: &mut Layout, vacant: Cell) -> bool {
    // Extend the neighbors along a shared edge. This is only used in the rendered
    // layout, so docking a window restores the section to its original slot.
    let adjacent = |c: Cell, side| {
        (match side {
            0 => c.y + c.h == vacant.y,
            1 => c.y == vacant.y + vacant.h,
            2 => c.x + c.w == vacant.x,
            _ => c.x == vacant.x + vacant.w,
        }) && if side < 2 {
            c.x >= vacant.x && c.x + c.w <= vacant.x + vacant.w
        } else {
            c.y >= vacant.y && c.y + c.h <= vacant.y + vacant.h
        }
    };
    let Some(side) = (0..4).find(|&side| {
        let horizontal = side >= 2;
        let (start, count) = if horizontal {
            (vacant.y, vacant.h)
        } else {
            (vacant.x, vacant.w)
        };
        (start..start + count).all(|line| {
            layout.sections.iter().any(|p| {
                let (start, count) = if horizontal {
                    (p.cell.y, p.cell.h)
                } else {
                    (p.cell.x, p.cell.w)
                };
                !p.hidden && adjacent(p.cell, side) && (start..start + count).contains(&line)
            })
        })
    }) else {
        return false;
    };
    for p in &mut layout.sections {
        if !p.hidden && adjacent(p.cell, side) {
            match side {
                0 => p.cell.h += vacant.h,
                1 => {
                    p.cell.y = vacant.y;
                    p.cell.h += vacant.h;
                }
                2 => p.cell.w += vacant.w,
                _ => {
                    p.cell.x = vacant.x;
                    p.cell.w += vacant.w;
                }
            }
        }
    }
    true
}

/// Moves (`resize == false`) or resizes a cell by whole cells, keeping it in the grid and at
/// least `min` big.
pub fn nudge(c: Cell, dx: i32, dy: i32, resize: bool, min: (u16, u16)) -> Cell {
    let clamp = |v: i32, lo: u16, hi: u16| v.clamp(lo as i32, hi.max(lo) as i32) as u16;
    if resize {
        Cell {
            w: clamp(c.w as i32 + dx, min.0, COLUMNS - c.x),
            h: clamp(c.h as i32 + dy, min.1, ROWS - c.y),
            ..c
        }
    } else {
        Cell {
            x: clamp(c.x as i32 + dx, 0, COLUMNS - c.w),
            y: clamp(c.y as i32 + dy, 0, ROWS - c.h),
            ..c
        }
    }
}

/// Makes room for a new `need`-sized section (columns, rows) by taking rows from the bottom of
/// a section that can spare them. Plugin sections stay together: a section that already has a
/// plugin section right below it gives first; otherwise the one with the most rows to spare
/// (Microphone wins ties). Returns the freed cell, already removed from the donor.
pub fn carve(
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

    /// Keeps one plugin section per effect: places new ones, drops removed ones (giving their
    /// rows back to the section above). Saves when something changed, unless `quiet`.
    pub(crate) fn sync_plugin_sections(&mut self, quiet: bool) {
        if !self.ws.fx_known {
            return;
        }
        let ids: Vec<String> = self.fx.effects.iter().map(|e| e.id.clone()).collect();
        let mut changed = false;
        let layout = &mut self.ws.desktop.workspace;
        let gone: Vec<Placement> = layout
            .sections
            .iter()
            .filter(|p| matches!(&p.section, SectionId::Plugin(id) if !ids.contains(id)))
            .cloned()
            .collect();
        for g in gone {
            layout.sections.retain(|p| p.section != g.section);
            if !g.hidden
                && let Some(above) = layout.sections.iter_mut().find(|p| {
                    !p.hidden && p.cell.x == g.cell.x && p.cell.w == g.cell.w && {
                        p.cell.y + p.cell.h == g.cell.y
                    }
                })
            {
                above.cell.h += g.cell.h;
            }
            changed = true;
        }
        let plugin = self
            .sections
            .spec(&SectionId::Plugin(String::new()))
            .cloned()
            .expect("plugin template");
        let mut no_room = Vec::new();
        // in reverse, so that carving under the microphone keeps the chain order top-down
        for id in ids.iter().rev() {
            let sid = SectionId::Plugin(id.clone());
            if self.ws.desktop.workspace.get(&sid).is_some() {
                continue;
            }
            let fixed_min: Vec<(SectionId, (u16, u16))> = self
                .sections
                .fixed()
                .map(|(i, s)| (i.clone(), s.min))
                .collect();
            let min_of = |s: &SectionId| {
                fixed_min
                    .iter()
                    .find(|(i, _)| i == s)
                    .map_or(plugin.min, |(_, m)| *m)
            };
            let layout = &mut self.ws.desktop.workspace;
            let spot = layout
                .free_spot(plugin.size.0, plugin.size.1)
                .or_else(|| carve(layout, plugin.size, min_of))
                .or_else(|| layout.free_spot(plugin.min.0, plugin.min.1));
            let (cell, hidden) = match spot {
                Some(c) => (c, false),
                None => {
                    no_room.push(id.clone());
                    (Cell::new(0, 0, plugin.size.0, plugin.size.1), true)
                }
            };
            layout.sections.push(Placement {
                section: sid,
                cell,
                hidden,
            });
            changed = true;
        }
        for id in no_room {
            let title = self.section_title(&SectionId::Plugin(id));
            self.toast(format!(
                "No room on the Workspace for {title}. Open its controls in Routing, or resize \
                 a section and show it from Add section."
            ));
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
        let mut rendered = self.layout().clone();
        let mut vacancies = Vec::new();
        for p in &mut rendered.sections {
            if !p.hidden && self.detached(&p.section) {
                p.hidden = true;
                vacancies.push(p.cell);
            }
        }
        if !vacancies
            .into_iter()
            .all(|cell| fill_vacancy(&mut rendered, cell))
        {
            self.ws.stacked = true;
            self.stacked_sections(ui);
            return;
        }
        ui.allocate_rect(area, Sense::hover());
        let grid = Grid::new(area);
        for p in rendered.sections.iter().filter(|p| !p.hidden) {
            if self.sections.spec(&p.section).is_none() {
                continue;
            }
            let rect = grid.rect(p.cell);
            self.section_frame(ui, &p.section, Some((&grid, &rendered, p, rect)));
            self.resize_handles(ui, &grid, &rendered, p, rect);
        }
        self.arrange_preview(ui, &grid);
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
                left: 14,
                right: 14,
                top: 8,
                bottom: 12,
            });
        let mut body = |ui: &mut Ui| {
            let header = self.section_header(ui, id, &title, placement.is_some());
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
                    if let Some(source) = header.dnd_release_payload::<SectionId>()
                        && let Some(target) = self.layout().get(id).map(|p| p.cell)
                    {
                        self.try_place(&source, target, true);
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
                    ui.set_clip_rect(rect.intersect(ui.clip_rect()).expand(1.0));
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
                let label = egui::Label::new(theme::caption(title))
                    .truncate()
                    .selectable(false)
                    .sense(Sense::click_and_drag());
                let header = ui
                    .add(label)
                    .on_hover_cursor(egui::CursorIcon::Grab)
                    .on_hover_text(if draggable {
                        "Drag to move · Arrow keys move · Shift+arrows resize"
                    } else {
                        "Drag onto another section title to swap"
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
                    let b = ui
                        .add(
                            egui::Button::new(RichText::new("•••").size(9.0).color(theme::DIM))
                                .frame(false)
                                .min_size(Vec2::new(26.0, 22.0)),
                        )
                        .on_hover_text("Section actions");
                    let label = format!("{title} actions");
                    b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
                    egui::Popup::menu(&b).show(|ui| {
                        ui.set_min_width(170.0);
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
            });
        }
        let min = self.min_of(&p.section);
        let Some(drag) = self.ws.drag.as_mut() else {
            return;
        };
        if drag.section != p.section || drag.mode != mode {
            return;
        }
        if resp.dragged() {
            let (pointer, pointer_delta) = resp.ctx.input(|i| {
                let pos = i.pointer.interact_pos();
                let delta = pos
                    .zip(i.pointer.press_origin())
                    .map_or(Vec2::ZERO, |(b, a)| b - a);
                (pos, delta)
            });
            let dx = (pointer_delta.x / grid.cell.x).round() as i32;
            let dy = (pointer_delta.y / grid.cell.y).round() as i32;
            drag.target = match mode {
                DragMode::Move => {
                    resp.ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                    pointer
                        .and_then(|pos| {
                            rendered.sections.iter().find(|other| {
                                !other.hidden
                                    && other.section != p.section
                                    && grid.rect(other.cell).contains(pos)
                            })
                        })
                        .map_or_else(
                            || nudge(drag.origin, dx, dy, false, min),
                            |other| other.cell,
                        )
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
            self.try_place(&drag.section, drag.target, drag.mode == DragMode::Move);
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
        if drag.target == drag.origin {
            return;
        }
        let (w, h) = self.min_of(&drag.section);
        let next = (drag.target.w >= w && drag.target.h >= h)
            .then(|| {
                reflow(
                    self.layout(),
                    &drag.section,
                    drag.target,
                    drag.mode == DragMode::Move,
                    |id| self.min_of(id),
                )
            })
            .flatten();
        let ok = next.is_some();
        let color = if ok { theme::ACCENT } else { theme::LIVE };
        let r = grid.rect(drag.target);
        let painter = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            Id::unique("arrange-preview"),
        ));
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
        assert_eq!(nudge(c, 0, 20, true, (4, 5)), Cell::new(0, 0, 5, ROWS));
        assert_eq!(nudge(c, 0, 20, false, (4, 5)), Cell::new(0, 7, 5, 11));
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
    fn plugin_sections_are_carved_together_from_the_roomiest_section() {
        let mut l = Layout::default();
        let min = |s: &SectionId| match s {
            SectionId::Microphone => (4, 5),
            SectionId::Output => (4, 8),
            _ => (4, 4),
        };
        let place = |l: &mut Layout, id: &str| {
            let c = carve(l, (5, 3), min).unwrap();
            l.sections.push(Placement {
                section: SectionId::Plugin(id.into()),
                cell: c,
                hidden: false,
            });
            c
        };
        // Soundboard (12 rows) spares the most
        assert_eq!(place(&mut l, "b"), Cell::new(5, 9, 7, 3));
        // and gives again, above the first plugin
        assert_eq!(place(&mut l, "a"), Cell::new(5, 6, 7, 3));
        assert_eq!(l.get(&SectionId::Soundboard).unwrap().cell.h, 6);
        // then Output (3 rows to spare)
        assert_eq!(place(&mut l, "c"), Cell::new(0, 15, 5, 3));
        for (i, a) in l.sections.iter().enumerate() {
            for b in &l.sections[i + 1..] {
                assert!(!a.cell.overlaps(&b.cell), "{a:?} / {b:?}");
            }
        }
    }
}
