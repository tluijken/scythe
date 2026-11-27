use std::collections::HashSet;

use egui::{Align2, Color32, CornerRadius, Id, Mesh, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use scythe_core::folders::RowShow;
use scythe_core::groups::GroupedControl;
use scythe_core::units::format_db;
use scythe_core::{EnvelopeKind, ItemId, TimeRange, TrackId};
use scythe_engine::MediaState;

use crate::app::{ScytheApp, Selection};
use crate::theme::{
    self, ACCENT, BG, LANE, LANE_SELECTED, PANEL, RAISED, RAISED_HI, TEXT, TEXT_DIM, TEXT_MID, track_color, with_alpha,
};
use crate::ui::widgets::{self, Icon, text_pill};
use crate::ui::window::{WindowKind, scythe_window};

pub(super) const HEADER_W: f32 = 236.0;
const RULER_H: f32 = 52.0;
/// Track header layout needs this much height for its button row.
const FULL_ROW_H: f32 = 56.0;
const ROW_GAP: f32 = 4.0;
/// Height of the tempo map's lane at the top ("Track: Toggle show master tempo envelope").
const TEMPO_ROW_H: f32 = 72.0;
/// Height of a track inside a folder set to small.
const SMALL_ROW_H: f32 = 26.0;

/// Maps between project time and screen x for the lanes.
#[derive(Clone, Copy)]
struct TimeAxis {
    left: f32,
    start: f64,
    pps: f64,
}

impl TimeAxis {
    fn x(&self, t: f64) -> f32 {
        self.left + ((t - self.start) * self.pps) as f32
    }

    fn t(&self, x: f32) -> f64 {
        self.start + (x - self.left) as f64 / self.pps
    }
}

/// Heights a track can be dragged to, per lane.
const TRACK_HEIGHTS: std::ops::RangeInclusive<f32> = 30.0..=400.0;

/// A track's height per lane: its own (`TRACKHEIGHT`), else the view's.
fn track_height(app: &ScytheApp, t: &scythe_core::Track) -> f32 {
    t.height.unwrap_or(app.view.row_h)
}

/// The lower edge of a track's header: drag it to set that track's height, as in REAPER;
/// double-click it to follow the view's track height again. Every track has one, at every folder
/// level, also inside a folder set to small (`small`: the row is one lane high). Registered after
/// the header, so it wins over the header's own drag (moving the track) along that edge.
fn track_resize_edge(
    app: &mut ScytheApp,
    ui: &mut Ui,
    head: Rect,
    rows: Rect,
    track: &scythe_core::Track,
    small: bool,
) {
    let edge = Rect::from_min_max(pos2(head.left(), head.bottom() - 4.0), pos2(head.right(), head.bottom() + ROW_GAP))
        .intersect(rows);
    if edge.height() <= 0.0 {
        return;
    }
    let resp = ui
        .interact(edge, Id::unique(("track-height", track.id)), Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::ResizeVertical)
        .on_hover_text("Drag to set this track's height; double-click for the default");
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Height of {}", track.name)));
    let id = track.id;
    if resp.double_clicked() {
        app.change_view(|p| {
            if let Some(t) = p.track_mut(id) {
                t.height = None;
            }
        });
    } else if resp.dragged()
        && let Some(y) = resp.interact_pointer_pos().map(|p| p.y)
    {
        // A compact row is one lane high whatever lanes the track has.
        let lanes = if small { 1.0 } else { track.height_in_lanes().max(1) as f32 };
        let h = ((y - head.top()) / lanes).clamp(*TRACK_HEIGHTS.start(), *TRACK_HEIGHTS.end()).round();
        if track.height != Some(h) {
            app.change_view(|p| {
                if let Some(t) = p.track_mut(id) {
                    t.height = Some(h);
                }
            });
        }
    }
}

/// Where each track's row sits, from the top of the track list: a track with fixed lanes is
/// one track height per lane (REAPER's big lanes), a track in a folder set to small is
/// [`SMALL_ROW_H`] high, one in a collapsed folder takes no room.
struct RowLayout {
    tops: Vec<f32>,
    heights: Vec<f32>,
}

impl RowLayout {
    fn new(app: &ScytheApp) -> Self {
        let mut top = 0.0;
        let (mut tops, mut heights) = (Vec::new(), Vec::new());
        for (t, show) in app.project.tracks.iter().zip(app.project.row_shows()) {
            let h = match show {
                RowShow::Hidden => {
                    tops.push(top);
                    heights.push(0.0);
                    continue;
                }
                // A folder set to small shows its children compact, unless one has a height of its own.
                RowShow::Small => t.height.unwrap_or(SMALL_ROW_H.min(app.view.row_h)),
                RowShow::Normal => track_height(app, t) * t.height_in_lanes() as f32,
            };
            tops.push(top);
            heights.push(h);
            top += h + ROW_GAP;
        }
        RowLayout { tops, heights }
    }

    fn total(&self) -> f32 {
        self.tops
            .iter()
            .zip(&self.heights)
            .filter(|(_, h)| **h > 0.0)
            .map(|(t, h)| t + h + ROW_GAP)
            .next_back()
            .unwrap_or(0.0)
    }

    /// The row at `y` from the top of the track list (the last for below it).
    fn index_at(&self, y: f32) -> usize {
        let i = self.tops.partition_point(|&t| t <= y).saturating_sub(1);
        (0..=i).rev().find(|&k| self.heights[k] > 0.0).unwrap_or(i)
    }
}

pub fn show(app: &mut ScytheApp, ui: &mut Ui, rect: Rect) {
    ui.painter().rect_filled(rect, CornerRadius::same(18), PANEL);
    let inner = rect.shrink(8.0);
    let lanes_left = inner.left() + HEADER_W + 8.0;
    let lanes_w = (inner.right() - lanes_left).max(50.0);

    // Window managers often resize right after the first frame, so a fit stays pending until
    // the lane width has been stable for a frame.
    if let Some(range) = app.view.fit {
        app.view.px_per_sec = lanes_w as f64 / range.length().max(0.1);
        app.view.start = range.start;
        let last: Option<f32> = ui.data(|d| d.get_temp(Id::unique("fit-width")));
        if last == Some(lanes_w) {
            app.view.fit = None;
        }
        ui.data_mut(|d| d.insert_temp(Id::unique("fit-width"), lanes_w));
        ui.ctx().request_repaint();
    }
    let ruler = Rect::from_min_max(inner.min, pos2(inner.right(), inner.top() + RULER_H));
    let mut rows = Rect::from_min_max(pos2(inner.left(), ruler.bottom() + 6.0), inner.max);
    // The tempo map's lane sits above the tracks and stays put while they scroll.
    let tempo_row = app.view.tempo_envelope.then(|| {
        let row = Rect::from_min_size(rows.min, vec2(rows.width(), TEMPO_ROW_H));
        rows.min.y = row.bottom() + ROW_GAP;
        row
    });

    handle_scroll(app, ui, inner, lanes_left, rows);
    follow_playhead(app, lanes_w);
    let axis = TimeAxis { left: lanes_left, start: app.view.start, pps: app.view.px_per_sec };

    ruler_header(app, ui, Rect::from_min_max(ruler.min, pos2(lanes_left - 8.0, ruler.bottom())));
    ruler_timeline(app, ui, Rect::from_min_max(pos2(lanes_left, ruler.top()), ruler.max), axis);

    if let Some(row) = tempo_row {
        let clip = ui.painter().with_clip_rect(row);
        let head = Rect::from_min_size(row.min, vec2(HEADER_W, row.height()));
        clip.rect_filled(head, CornerRadius::same(12), RAISED);
        let area = Rect::from_min_max(pos2(lanes_left, row.top()), row.max);
        crate::ui::envelope_lanes::tempo_row(app, ui, &clip, head, area, axis.start, axis.pps);
    }
    let clip = ui.painter().with_clip_rect(rows);
    track_rows(app, ui, rows, axis, &clip);

    // Loop shading and playhead span the ruler and the rows.
    let span = Rect::from_min_max(pos2(lanes_left, ruler.top() + 26.0), rows.max);
    let lane_clip = ui.painter().with_clip_rect(Rect::from_min_max(pos2(lanes_left, ruler.top()), inner.max));
    if app.project.loop_enabled
        && let Some(sel) = app.project.time_selection
    {
        let r = Rect::from_min_max(pos2(axis.x(sel.start), rows.top()), pos2(axis.x(sel.end), rows.bottom()));
        lane_clip.rect_filled(r, CornerRadius::same(8), with_alpha(ACCENT, 18));
    }
    let px = axis.x(app.position());
    if px >= lanes_left - 1.0 && px <= inner.right() {
        lane_clip.rect_filled(
            Rect::from_min_max(pos2(px - 1.0, span.top()), pos2(px + 1.0, span.bottom())),
            CornerRadius::same(2),
            ACCENT,
        );
        lane_clip.circle_filled(pos2(px, span.top() + 6.0), 6.0, ACCENT);
    }
    if app.is_playing() {
        ui.ctx().request_repaint_after(crate::ui::MOVING_FRAME);
    }
}

fn handle_scroll(app: &mut ScytheApp, ui: &Ui, area: Rect, lanes_left: f32, rows: Rect) {
    let hover = ui.ctx().input(|i| i.pointer.hover_pos());
    // Not through a window over the lanes (the audio device window's own scrolling, say).
    let Some(pos) = hover.filter(|p| area.contains(*p) && ui.rect_contains_pointer(area)) else { return };
    let (scroll, zoom, mods) = ui.ctx().input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers));
    if zoom != 1.0 && pos.x >= lanes_left {
        let axis = TimeAxis { left: lanes_left, start: app.view.start, pps: app.view.px_per_sec };
        let anchor = axis.t(pos.x);
        app.view.px_per_sec = (app.view.px_per_sec * zoom as f64).clamp(2.0, 2000.0);
        app.view.start = (anchor - (pos.x - lanes_left) as f64 / app.view.px_per_sec).max(0.0);
        return;
    }
    if scroll == egui::Vec2::ZERO {
        return;
    }
    let content_h = RowLayout::new(app).total();
    let max_scroll = (content_h - rows.height()).max(0.0);
    if mods.shift || scroll.x.abs() > scroll.y.abs() || max_scroll == 0.0 {
        let dx = if scroll.x != 0.0 { scroll.x } else { scroll.y };
        app.view.start = (app.view.start - dx as f64 / app.view.px_per_sec).max(0.0);
    } else {
        app.view.track_scroll = (app.view.track_scroll - scroll.y).clamp(0.0, max_scroll);
    }
}

/// Pages the view when the playhead runs off the right edge, like REAPER's auto-scroll.
fn follow_playhead(app: &mut ScytheApp, lanes_w: f32) {
    if !app.is_playing() {
        return;
    }
    let visible = lanes_w as f64 / app.view.px_per_sec;
    let pos = app.position();
    if pos > app.view.start + visible * 0.95 || pos < app.view.start {
        app.view.start = (pos - visible * 0.05).max(0.0);
    }
}

fn ruler_header(app: &mut ScytheApp, ui: &mut Ui, rect: Rect) {
    let label = "Add track";
    let w = widgets::text_width(ui, label, theme::semibold(12.0)) + 40.0;
    let top = Rect::from_min_max(rect.min, pos2(rect.right(), rect.center().y));
    crate::ui::editing::switches(app, ui, top);
    let rect = Rect::from_min_max(pos2(rect.left(), rect.center().y), rect.max);
    ui.painter().text(rect.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, "Tracks", theme::semibold(15.0), TEXT);
    let btn = Rect::from_min_size(pos2(rect.right() - 8.0 - w, rect.center().y - 11.0), vec2(w, 22.0));
    let resp = ui.allocate_rect(btn, Sense::click()).on_hover_text("Insert new track (Ctrl+T)");
    resp.widget_info(|| widgets::button_info(ui, label));
    let bg = if resp.hovered() { RAISED_HI } else { RAISED };
    ui.painter().rect_filled(btn, CornerRadius::same(255), bg);
    widgets::paint_icon(
        ui,
        Rect::from_center_size(btn.left_center() + vec2(18.0, 0.0), vec2(14.0, 14.0)),
        Icon::Plus,
        TEXT,
        14.0,
    );
    ui.painter().text(btn.left_center() + vec2(30.0, 0.0), Align2::LEFT_CENTER, label, theme::semibold(12.0), TEXT);
    if resp.clicked() {
        app.add_track();
    }
}

/// Bars per grid line so that lines stay at least ~28 px apart.
fn grid_step(bar_px: f32) -> i64 {
    let mut step = 1;
    while bar_px * (step as f32) < 28.0 {
        step *= 2;
    }
    step
}

/// Snap-grid lines between bar lines, when they are at least 10 px apart.
fn sub_lines(app: &ScytheApp, axis: TimeAxis, right: f32) -> Vec<f64> {
    let p = &app.project;
    let grid = &p.editing.grid;
    let px = grid.step_seconds(&p.tempo, axis.start.max(0.0)) * axis.pps;
    if px < 10.0 {
        return Vec::new();
    }
    grid.lines_between(&p.tempo, axis.start.max(0.0), axis.t(right), 600)
}

/// Bar numbers and start times of the grid lines visible between `axis.start` and `right`.
fn bar_lines(tempo: &scythe_core::TempoMap, axis: TimeAxis, right: f32) -> Vec<(i64, f64)> {
    let tl = tempo.timeline();
    let step = grid_step((tempo.bar_seconds_at(axis.start.max(0.0)) * axis.pps) as f32);
    let first = tl.bar_beat(axis.start.max(0.0)).bar;
    let end = axis.t(right);
    let mut out = Vec::new();
    let mut bar = first - (first - 1).rem_euclid(step);
    loop {
        let t = tl.bar_start(bar);
        if t > end || out.len() > 4000 {
            break;
        }
        out.push((bar, t));
        bar += step;
    }
    out
}

fn ruler_timeline(app: &mut ScytheApp, ui: &mut Ui, rect: Rect, axis: TimeAxis) {
    let painter = ui.painter().with_clip_rect(rect);
    for (bar, t) in bar_lines(&app.project.tempo, axis, rect.right()) {
        let x = axis.x(t);
        painter.text(
            pos2(x + 2.0, rect.bottom() - 8.0),
            Align2::LEFT_CENTER,
            bar.to_string(),
            theme::mono(10.0),
            TEXT_DIM,
        );
    }

    // Tempo changes, labelled unless they crowd the previous label.
    let mut last_label = f32::NEG_INFINITY;
    let mut tempo_hits: Vec<(usize, Rect)> = Vec::new();
    for (i, pt) in app.project.tempo.points.iter().enumerate() {
        let x = axis.x(pt.time);
        if x < rect.left() - 40.0 || x > rect.right() {
            continue;
        }
        let prev = i.checked_sub(1).map(|j| &app.project.tempo.points[j]);
        let changed = prev.is_none_or(|p| (p.bpm - pt.bpm).abs() > 1e-6 || p.time_sig != pt.time_sig || p.linear);
        if !changed {
            continue;
        }
        painter.vline(x, (rect.bottom() - 18.0)..=(rect.bottom() - 2.0), Stroke::new(1.0, theme::YELLOW));
        tempo_hits
            .push((i, Rect::from_min_max(pos2(x - 4.0, rect.bottom() - 26.0), pos2(x + 30.0, rect.bottom() - 2.0))));
        if x - last_label > 46.0 {
            let mut label = format!("{}", (pt.bpm * 10.0).round() / 10.0);
            if let Some((n, d)) = pt.time_sig {
                label.push_str(&format!(" {n}/{d}"));
            }
            painter.text(
                pos2(x + 3.0, rect.bottom() - 20.0),
                Align2::LEFT_CENTER,
                label,
                theme::mono(9.0),
                theme::YELLOW,
            );
            last_label = x;
        }
    }

    if let Some(sel) = app.project.time_selection {
        let color = if app.project.loop_enabled { ACCENT } else { with_alpha(TEXT_DIM, 160) };
        let r =
            Rect::from_min_max(pos2(axis.x(sel.start), rect.top() + 28.0), pos2(axis.x(sel.end), rect.top() + 32.0));
        painter.rect_filled(r, CornerRadius::same(255), color);
    }

    let markers = &app.project.markers;
    let mut pills: Vec<(usize, Rect)> = Vec::new();
    for (i, m) in markers.iter().enumerate() {
        let x = axis.x(m.position);
        // A pill never runs into the next marker; when squeezed it shrinks to its colour dot.
        let room = markers.get(i + 1).map_or(f32::INFINITY, |n| axis.x(n.position) - x - 4.0);
        let label = if m.name.is_empty() { m.index.to_string() } else { m.name.clone() };
        let dot = m.color.map_or(TEXT_DIM, |c| Color32::from_rgb(c.r, c.g, c.b));
        let font = theme::semibold(11.0);
        let label = widgets::truncate(ui, &label, &font, room - 32.0);
        if label.chars().filter(|c| *c != '…').count() < 2 {
            painter.circle_filled(pos2(x + 4.0, rect.top() + 13.0), 3.0, dot);
            pills.push((i, Rect::from_center_size(pos2(x + 4.0, rect.top() + 13.0), vec2(10.0, 14.0))));
        } else {
            let w = (widgets::text_width(ui, &label, font.clone()) + 32.0).min(room);
            let pill = Rect::from_min_size(pos2(x, rect.top() + 2.0), vec2(w, 22.0));
            pills.push((i, pill));
            painter.rect_filled(pill, CornerRadius::same(255), RAISED);
            painter.circle_filled(pill.left_center() + vec2(11.0, 0.0), 3.0, dot);
            painter.text(pill.left_center() + vec2(20.0, 0.0), Align2::LEFT_CENTER, label, font, TEXT);
        }
        if let Some(end) = m.region_end {
            painter.hline(x..=axis.x(end), rect.top() + 25.0, Stroke::new(1.0, dot));
        }
    }

    let resp = ui.interact(rect, Id::unique("ruler"), Sense::click_and_drag());
    let bypass = ui.ctx().input(|i| i.modifiers.shift);
    if let Some(p) = resp.interact_pointer_pos() {
        let t = app.snap(axis.t(p.x).max(0.0), bypass);
        if resp.drag_started() {
            ui.data_mut(|d| d.insert_temp(Id::unique("ruler-anchor"), t));
        }
        if resp.dragged() {
            let anchor: f64 = ui.data(|d| d.get_temp(Id::unique("ruler-anchor"))).unwrap_or(t);
            let range = TimeRange::new(anchor, t);
            app.set_loop_range((!range.is_empty()).then_some(range));
        }
        if resp.clicked() {
            app.set_cursor(t);
            crate::ui::toolbars::mouse_action(app, ui, "MM_CTX_RULER_CLK");
        }
    }
    if resp.drag_stopped() {
        app.end_gesture();
    }
    if resp.double_clicked() && !crate::ui::toolbars::mouse_action(app, ui, "MM_CTX_RULER_DBLCLK") {
        app.edit("Clear loop points", |p| p.time_selection = None);
    }
    resp.on_hover_text("Click to move the cursor · drag to set loop points · double-click to clear");
    tempo_markers(app, ui, tempo_hits);

    // Marker pills sit on top of the ruler: click jumps, double-click renames, right-click deletes.
    for (i, pill) in pills {
        let r = ui
            .interact(pill, Id::unique(("marker", i)), Sense::click())
            .on_hover_text("Click to jump · double-click to rename · right-click to delete");
        let Some(m) = app.project.markers.get(i).cloned() else { continue };
        if r.clicked() {
            app.set_cursor(m.position);
        }
        if r.double_clicked() {
            app.view.renaming_marker = Some((i, m.name.clone()));
            ui.memory_mut(|mem| mem.request_focus(Id::unique("marker-rename")));
        }
        if r.secondary_clicked() {
            app.edit("Delete marker", |p| {
                p.markers.remove(i);
            });
            break;
        }
    }
    if let Some((i, mut name)) = app.view.renaming_marker.take()
        && let Some(m) = app.project.markers.get(i).cloned()
    {
        let r = Rect::from_min_size(pos2(axis.x(m.position), rect.top() + 2.0), vec2(180.0, 22.0));
        ui.painter().rect_filled(r, CornerRadius::same(255), RAISED_HI);
        let field = egui::TextEdit::singleline(&mut name)
            .id(Id::unique("marker-rename"))
            .frame(egui::Frame::NONE)
            .font(theme::semibold(11.0));
        let edit = ui.put(r.shrink2(vec2(10.0, 2.0)), field);
        let cancel = ui.input(|inp| inp.key_pressed(egui::Key::Escape));
        if edit.lost_focus() && !cancel {
            app.edit("Rename marker", |p| p.markers[i].name = name.clone());
        } else if !cancel {
            app.view.renaming_marker = Some((i, name));
        }
    }
}

const RAZOR_ANCHOR: &str = "razor-anchor";

fn razor_dragging(ui: &Ui) -> bool {
    ui.data(|d| d.get_temp::<Pos2>(Id::unique(RAZOR_ANCHOR))).is_some()
}

/// Razor edits: Alt+drag anywhere on the lanes, over items too, marks the same time range on
/// every track it crosses; Shift+Alt adds to the existing areas. Read from the raw pointer, so
/// it works whichever widget is under it.
fn razor_drag(app: &mut ScytheApp, ui: &Ui, lanes: Rect, axis: TimeAxis, rows: Rect, layout: &RowLayout, scroll: f32) {
    let id = Id::unique(RAZOR_ANCHOR);
    let (pressed, down, alt, shift, ctrl, pos) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.modifiers.alt,
            i.modifiers.shift,
            i.modifiers.command,
            i.pointer.interact_pos(),
        )
    });
    if pressed
        && alt
        && let Some(p) = pos.filter(|p| lanes.contains(*p))
    {
        ui.data_mut(|d| d.insert_temp(id, p));
        ui.data_mut(|d| d.insert_temp(id.with("base"), if shift { app.razor.clone() } else { Vec::new() }));
    }
    let Some(anchor) = ui.data(|d| d.get_temp::<Pos2>(id)) else { return };
    if let Some(p) = pos {
        let (t0, t1) =
            (app.snap(axis.t(anchor.x.min(p.x)).max(0.0), false), app.snap(axis.t(anchor.x.max(p.x)), false));
        let row_of = |y: f32| layout.index_at(y - rows.top() + scroll);
        let (first, last) = (row_of(anchor.y.min(p.y)), row_of(anchor.y.max(p.y)));
        let mut areas: Vec<(TrackId, TimeRange)> = ui.data(|d| d.get_temp(id.with("base"))).unwrap_or_default();
        if t1 > t0 {
            let range = TimeRange::new(t0, t1);
            areas.extend(
                app.project
                    .tracks
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| (first..=last).contains(i) && layout.heights[*i] > 0.0)
                    .map(|(_, t)| (t.id, range)),
            );
        }
        if ctrl {
            // Ctrl+Alt marks the tracks' visible envelopes instead of their items.
            app.razor_envelopes = areas
                .iter()
                .flat_map(|&(t, r)| {
                    let kinds: Vec<_> = app
                        .project
                        .track(t)
                        .map(|tr| tr.envelopes.iter().filter(|e| e.visible).map(|e| e.kind).collect())
                        .unwrap_or_default();
                    kinds.into_iter().map(move |k| (t, k, r))
                })
                .collect();
            app.razor.clear();
        } else {
            app.razor = areas;
            app.razor_envelopes.clear();
        }
    }
    if !down {
        ui.data_mut(|d| d.remove::<Pos2>(id));
        if !app.razor.is_empty() {
            app.multi.clear();
            app.sel.item = None;
        }
    }
}

/// Tempo markers on the ruler, as in REAPER: double-click or the menu's "Edit time signature
/// marker..." opens their dialog, Alt+click or "Remove time signature marker" removes them.
fn tempo_markers(app: &mut ScytheApp, ui: &mut Ui, hits: Vec<(usize, Rect)>) {
    for (i, r) in hits {
        let Some(point) = app.project.tempo.points.get(i).cloned() else { continue };
        let resp = ui
            .interact(r, Id::unique(("tempo-marker", i)), Sense::click())
            .on_hover_text("Tempo marker: double-click to edit · Alt+click to remove · right-click for more");
        let alt = ui.input(|inp| inp.modifiers.alt);
        let mut remove = resp.clicked() && alt;
        if resp.clicked() && !alt {
            app.set_cursor(point.time);
        }
        if resp.double_clicked() {
            app.view.tempo_edit = Some((i, point.clone()));
        }
        resp.context_menu(|ui| {
            if menu_item(ui, "Edit time signature marker...", "Doubleclick") {
                app.view.tempo_edit = Some((i, point.clone()));
                ui.close();
            }
            if menu_item(ui, "Remove time signature marker", "Alt+Click") {
                remove = true;
                ui.close();
            }
        });
        if remove {
            app.edit("Remove tempo marker", |p| {
                p.change_tempo(|t| {
                    if i < t.points.len() {
                        t.points.remove(i);
                    }
                    t.settle();
                })
            });
            app.view.tempo_edit = None;
            break;
        }
    }
    tempo_dialog(app, ui);
}

fn menu_item(ui: &mut Ui, label: &str, hint: &str) -> bool {
    ui.add(egui::Button::new(label).shortcut_text(hint)).clicked()
}

/// REAPER's tempo marker dialog: the tempo, an optional new time signature and whether the
/// tempo ramps to the next marker.
fn tempo_dialog(app: &mut ScytheApp, ui: &mut Ui) {
    let Some((i, mut draft)) = app.view.tempo_edit.take() else { return };
    let mut open = true;
    let (mut apply, mut cancel) = (false, false);
    scythe_window("tempo-marker", "Edit time signature marker", WindowKind::Dialog).anchored().show(
        ui.ctx(),
        &mut open,
        |ui| {
            egui::Grid::new("tempo-edit").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                ui.label("Position");
                ui.label(app.project.tempo.format_bar_beat(draft.time));
                ui.end_row();
                ui.label("BPM");
                ui.add(egui::DragValue::new(&mut draft.bpm).range(1.0..=960.0).speed(0.1).fixed_decimals(3));
                ui.end_row();
                let mut has_sig = draft.time_sig.is_some();
                ui.label("Time signature");
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut has_sig, "Set").changed() {
                        let current = app.project.tempo.time_sig_at(draft.time);
                        draft.time_sig = has_sig.then_some(current);
                    }
                    if let Some((n, d)) = &mut draft.time_sig {
                        ui.add(egui::DragValue::new(n).range(1..=255));
                        ui.label("/");
                        ui.add(egui::DragValue::new(d).range(1..=128));
                    }
                });
                ui.end_row();
            });
            ui.checkbox(&mut draft.linear, "Gradually transition tempo to next marker");
            ui.horizontal(|ui| {
                apply = ui.button("OK").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        },
    );
    if apply {
        let (bpm, sig, linear) = (draft.bpm, draft.time_sig, draft.linear);
        app.edit("Edit tempo marker", |p| p.change_tempo(|t| _ = t.edit_point(i, bpm, sig, linear)));
    } else if open && !cancel {
        app.view.tempo_edit = Some((i, draft));
    }
}

fn track_rows(app: &mut ScytheApp, ui: &mut Ui, rows: Rect, axis: TimeAxis, clip: &egui::Painter) {
    let levels = app.project.folder_levels();
    let any_solo = app.project.any_solo();
    let routing = app.project.solo_routing();
    let grid = bar_lines(&app.project.tempo, axis, rows.right());
    let subs = if app.project.editing.grid.lines { sub_lines(app, axis, rows.right()) } else { Vec::new() };
    let n = app.project.tracks.len();
    let scroll = app.view.track_scroll;
    let layout = RowLayout::new(app);
    // An item dragged onto a later track moves there mid-frame and would be drawn (and its
    // widget registered) a second time on that row.
    let mut drawn = HashSet::new();
    let row_rect = |i: usize| {
        let top = rows.top() + layout.tops[i] - scroll;
        Rect::from_min_size(pos2(rows.left(), top), vec2(rows.width(), layout.heights[i]))
    };

    // Marquee selection: dragging on empty lane space. Registered first, so items and lanes
    // (which only take clicks) stay on top.
    let mut marquee_rect = None;
    let lanes_area = Rect::from_min_max(pos2(axis.left, rows.top()), rows.max);
    let marquee = ui.interact(lanes_area, Id::unique("lanes-marquee"), Sense::drag());
    let anchor_id = Id::unique("marquee-anchor");
    razor_drag(app, ui, lanes_area, axis, rows, &layout, scroll);
    if marquee.drag_started()
        && !razor_dragging(ui)
        && !crate::ui::comp::swiping(ui)
        && let Some(p) = marquee.interact_pointer_pos()
    {
        ui.data_mut(|d| d.insert_temp(anchor_id, p));
    }
    let anchor: Option<Pos2> = ui.data(|d| d.get_temp(anchor_id));
    if let (Some(a), Some(p)) = (anchor, marquee.interact_pointer_pos())
        && (marquee.dragged() || marquee.drag_stopped())
    {
        let r = Rect::from_two_pos(a, p);
        if marquee.dragged() {
            marquee_rect = Some(r);
        }
        if marquee.drag_stopped() {
            let (t0, t1) = (axis.t(r.left()), axis.t(r.right()));
            let row_of = |y: f32| layout.index_at(y - rows.top() + scroll);
            let (first, last) = (row_of(r.top()), row_of(r.bottom()));
            let hits: Vec<(TrackId, ItemId)> = app
                .project
                .tracks
                .iter()
                .enumerate()
                .filter(|(i, _)| (first..=last).contains(i) && layout.heights[*i] > 0.0)
                .flat_map(|(_, t)| {
                    t.items.iter().filter(|it| it.end() > t0 && it.position < t1).map(move |it| (t.id, it.id))
                })
                .collect();
            if !ui.ctx().input(|i| i.modifiers.command) {
                app.multi.clear();
            }
            app.multi.extend(hits.iter().map(|(_, id)| *id));
            if let Some(&(track, item)) = hits.first() {
                app.sel = Selection { track: Some(track), item: Some(item) };
            }
            ui.data_mut(|d| d.remove::<Pos2>(anchor_id));
        }
    }

    let mut clicked_track: Option<(TrackId, Option<f64>)> = None;
    let shows = app.project.row_shows();
    let parents = app.project.folder_parents();
    let dragging = crate::ui::folders::drag(ui).filter(|d| !d.mixer);
    for (i, &level) in levels.iter().enumerate() {
        let row = row_rect(i);
        if layout.heights[i] <= 0.0 || row.bottom() < rows.top() || row.top() > rows.bottom() {
            continue;
        }
        let fx_count = app.project.tracks[i].fx.len();
        let track = app.track_row(i);
        let row_h = if shows[i] == RowShow::Small { layout.heights[i] } else { track_height(app, &track) };
        let selected = app.is_track_selected(track.id);
        let audible = routing.heard(i);
        let color = track_color(track.color);

        // Header.
        let head = Rect::from_min_size(row.min, vec2(HEADER_W, row.height()));
        let head_resp = ui.interact(head.intersect(rows), Id::unique(("head", track.id)), Sense::click_and_drag());
        head_resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, selected, format!("Track {}", track.name))
        });
        clip.rect_filled(head, CornerRadius::same(12), if selected { RAISED_HI } else { RAISED });
        if selected && app.selected_tracks().len() > 1 {
            clip.rect_stroke(
                head,
                CornerRadius::same(12),
                Stroke::new(1.5, with_alpha(ACCENT, 160)),
                StrokeKind::Inside,
            );
        }
        if dragging.as_ref().is_some_and(|d| d.moving.contains(&i)) {
            clip.rect_filled(head, CornerRadius::same(12), with_alpha(ACCENT, 40));
        }
        // A line per enclosing folder, in the folder's colour, down the indent.
        let mut up = parents[i];
        while let Some(p) = up {
            let x = head.left() + 7.0 + levels[p] as f32 * 12.0;
            let c = track_color(app.project.tracks[p].color);
            clip.vline(x, (head.top() + 3.0)..=(head.bottom() - 3.0), Stroke::new(2.0, with_alpha(c, 170)));
            up = parents[p];
        }
        let indent = level as f32 * 12.0;
        let folder = track.folder_depth > 0;
        let dot =
            pos2(head.left() + 17.0 + indent + if folder { 12.0 } else { 0.0 }, head.top() + 19.0f32.min(row_h / 2.0));
        if folder {
            let chevron = Rect::from_center_size(pos2(dot.x - 14.0, dot.y), vec2(14.0, 16.0)).intersect(rows);
            if chevron.height() > 0.0 {
                crate::ui::folders::collapse_button(app, ui, chevron, track.id, track.folder_compact);
            }
            clip.rect_filled(Rect::from_center_size(dot, vec2(12.0, 10.0)), CornerRadius::same(3), color);
        } else {
            clip.circle_filled(dot, 5.0, color);
        }
        let dot_hit = Rect::from_center_size(dot, vec2(16.0, 16.0)).intersect(rows);
        if dot_hit.height() > 0.0
            && ui
                .interact(dot_hit, Id::unique(("track-color", track.id)), Sense::click())
                .on_hover_text("Track colour")
                .clicked()
        {
            app.view.color_picker = Some((track.id, dot, true));
        }
        let db = format_db(track.volume);
        let db_w = widgets::text_width(ui, &db, theme::mono(11.0));
        let has_groups = track.groups.groups() != 0;
        let name_max = head.right() - dot.x - 25.0 - db_w - if has_groups { 30.0 } else { 0.0 };
        let name = widgets::truncate(ui, &track.name, &theme::semibold(13.0), name_max);
        clip.text(pos2(dot.x + 13.0, dot.y), Align2::LEFT_CENTER, name, theme::semibold(13.0), TEXT);
        clip.text(pos2(head.right() - 12.0, dot.y), Align2::RIGHT_CENTER, db, theme::mono(11.0), TEXT_DIM);
        if has_groups {
            let badge = Rect::from_min_size(pos2(head.right() - 12.0 - db_w - 30.0, dot.y - 8.0), vec2(26.0, 16.0));
            if rows.contains_rect(badge) {
                crate::ui::groups::badge(app, ui, badge, &track.groups);
            }
        }

        let by = head.top() + row_h - 22.0;
        let btn = |k: f32| Rect::from_min_size(pos2(head.left() + 12.0 + k * 32.0, by - 2.0), vec2(28.0, 24.0));
        let full = row_h >= FULL_ROW_H;
        if full && rows.contains_rect(btn(0.0)) {
            let (mbg, mfg) = if track.muted { (theme::YELLOW, BG) } else { (RAISED_HI, TEXT_MID) };
            if text_pill(ui, btn(0.0), "M", theme::semibold(11.0), mbg, mfg).on_hover_text("Mute").clicked() {
                crate::ui::groups::toggle(app, track.id, GroupedControl::Mute);
            }
            crate::ui::groups::solo_button(app, ui, btn(1.0), &track);

            let arm_bg = if track.armed { theme::ARM_BG } else { RAISED_HI };
            let arm = ui.allocate_rect(btn(2.0), Sense::click()).on_hover_text("Arm for recording");
            arm.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::CheckBox, true, track.armed, "Arm for recording")
            });
            ui.painter().rect_filled(
                btn(2.0),
                CornerRadius::same(255),
                if arm.hovered() { widgets::lighten(arm_bg, 0.07) } else { arm_bg },
            );
            ui.painter().circle_filled(btn(2.0).center(), 4.0, if track.armed { theme::PINK } else { theme::ARM_OFF });
            if arm.clicked() {
                crate::ui::groups::toggle(app, track.id, GroupedControl::RecArm);
            }
            arm.context_menu(|ui| crate::ui::recording::track_menu(app, ui, track.id));
            crate::ui::folders::folder_button(app, ui, btn(3.0), track.id, level);
        }
        let fx_label = format!("{fx_count} fx");
        let fx_w = widgets::text_width(ui, &fx_label, theme::mono(10.0));
        if full {
            clip.text(
                pos2(head.right() - 12.0, by + 10.0),
                Align2::RIGHT_CENTER,
                &fx_label,
                theme::mono(10.0),
                TEXT_DIM,
            );
        }
        let meter = if full {
            Rect::from_min_max(
                pos2(head.left() + 12.0 + 4.0 * 32.0 + 6.0, by + 8.0),
                pos2(head.right() - 20.0 - fx_w, by + 12.0),
            )
        } else {
            Rect::from_min_max(
                pos2(head.left() + 12.0 + indent, head.top() + row_h - 6.0),
                pos2(head.right() - 12.0, head.top() + row_h - 3.0),
            )
        };
        // A track shown small has no room for a meter under its name.
        if row_h >= 32.0 {
            clip.rect_filled(meter, CornerRadius::same(255), BG);
            let (l, r) = app.levels.get(&track.id).copied().unwrap_or_default();
            let level = meter_fraction(l.max(r));
            if level > 0.0 && audible {
                let fill = Rect::from_min_size(meter.min, vec2(meter.width() * level, meter.height()));
                clip.rect_filled(fill, CornerRadius::same(255), color);
            }
        }
        if head_resp.clicked() {
            let mods = ui.ctx().input(|i| i.modifiers);
            app.click_track(track.id, mods);
        }
        if head_resp.double_clicked() {
            crate::ui::toolbars::mouse_action(app, ui, "MM_CTX_TCP_DBLCLK");
        }
        if head_resp.drag_started() {
            crate::ui::folders::start_drag(app, ui, track.id, false);
        }
        if shows[i] != RowShow::Hidden {
            track_resize_edge(app, ui, head, rows, &track, shows[i] == RowShow::Small);
        }

        // Lane.
        let lane = Rect::from_min_max(pos2(axis.left, row.top()), row.max);
        clip.rect_filled(lane, CornerRadius::same(12), if selected { LANE_SELECTED } else { LANE });
        let lane_painter = clip.with_clip_rect(lane.intersect(rows));
        for &t in &subs {
            lane_painter.vline(axis.x(t), lane.y_range(), Stroke::new(1.0, with_alpha(RAISED, 110)));
        }
        for &(_, t) in &grid {
            let x = axis.x(t);
            lane_painter.vline(x, lane.y_range(), Stroke::new(1.0, RAISED));
        }
        let lane_resp = ui.interact(lane.intersect(rows), Id::unique(("lane", track.id)), Sense::click());
        lane_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Lane {}", track.name)));
        if lane_resp.clicked() {
            let t = lane_resp.interact_pointer_pos().map(|p| axis.t(p.x));
            clicked_track = Some((track.id, t));
        }
        if lane_resp.double_clicked() {
            crate::ui::toolbars::mouse_action(app, ui, "MM_CTX_TRACK_DBLCLK");
        }

        if track.fixed_lanes && track.lane_count() > 1 {
            fixed_lanes(app, ui, clip, head, lane, rows, &track);
        }

        let dim = !audible || (any_solo && !track.solo && !audible);
        let items: Vec<(ItemId, usize)> = app.project.track(track.id).map_or_else(Vec::new, |t| {
            t.items.iter().filter(|it| drawn.insert(it.id)).map(|it| (it.id, it.lane())).collect()
        });
        for (id, item_lane) in items {
            let silent = !track.lane_plays(item_lane);
            draw_item(app, ui, &lane_painter, lane, axis, track.id, id, color, dim || silent);
        }
        crate::ui::comp::track_lanes(app, ui, &lane_painter, lane, &|t| axis.x(t), &|x| axis.t(x), track.id);
        if let Some(rec) = app.recording.as_ref().filter(|r| r.tracks.contains(&track.id)) {
            let now = app.engine.transport().position_seconds();
            // After the transport wrapped, the current pass runs from the loop start.
            let from = match rec.pass.looped {
                Some(r) if now < rec.pass.start => r.start,
                _ => rec.pass.start,
            };
            let r = Rect::from_min_max(pos2(axis.x(from), lane.top() + 4.0), pos2(axis.x(now), lane.bottom() - 4.0));
            lane_painter.rect_filled(r, CornerRadius::same(10), with_alpha(theme::PINK, 0x40));
            lane_painter.rect_stroke(r, CornerRadius::same(10), Stroke::new(1.5, theme::PINK), StrokeKind::Inside);
            lane_painter.text(
                r.left_top() + vec2(8.0, 10.0),
                Align2::LEFT_CENTER,
                "Recording",
                theme::semibold(10.0),
                TEXT,
            );
        }
        envelopes(app, ui, &lane_painter, lane, axis, track.id);
    }

    for &(track, _, range) in &app.razor_envelopes {
        let Some(i) = app.project.track_index(track) else { continue };
        let row = row_rect(i);
        let r = Rect::from_min_max(pos2(axis.x(range.start), row.top()), pos2(axis.x(range.end), row.bottom()));
        clip.rect_filled(r, CornerRadius::same(4), with_alpha(theme::YELLOW, 0x28));
        clip.rect_stroke(r, CornerRadius::same(4), Stroke::new(1.0, theme::YELLOW), StrokeKind::Inside);
    }
    for &(track, range) in &app.razor {
        let Some(i) = app.project.track_index(track) else { continue };
        let row = row_rect(i);
        let r = Rect::from_min_max(pos2(axis.x(range.start), row.top()), pos2(axis.x(range.end), row.bottom()));
        clip.rect_filled(r, CornerRadius::same(4), with_alpha(theme::PINK, 0x30));
        clip.rect_stroke(r, CornerRadius::same(4), Stroke::new(1.0, theme::PINK), StrokeKind::Inside);
    }

    if let Some(mut d) = dragging {
        let pointer = ui.ctx().input(|i| i.pointer.hover_pos());
        d.drop = pointer.and_then(|p| drop_under(app, &layout, p.y - rows.top() + scroll, &d.moving));
        if let Some(drop) = d.drop {
            let visible = |k: &usize| layout.heights[*k] > 0.0;
            let y = match (drop.before..n).find(visible) {
                Some(k) => row_rect(k).top() - ROW_GAP / 2.0,
                None => (0..n).rev().find(visible).map_or(rows.top(), |k| row_rect(k).bottom() + ROW_GAP / 2.0),
            };
            let x = rows.left() + 6.0 + drop.level as f32 * 12.0;
            crate::ui::folders::paint_drop_line(clip, pos2(x, y), pos2(rows.right() - 4.0, y));
        }
        let released = ui.ctx().input(|i| i.pointer.any_released());
        crate::ui::folders::set_drag(ui, Some(d));
        if released {
            crate::ui::folders::finish_drag(app, ui);
        }
        ui.ctx().request_repaint();
    }

    if let Some(r) = marquee_rect {
        clip.rect_filled(r, CornerRadius::same(4), with_alpha(ACCENT, 0x22));
        clip.rect_stroke(r, CornerRadius::same(4), Stroke::new(1.0, ACCENT), StrokeKind::Inside);
    }

    if let Some((track, t)) = clicked_track {
        app.set_track_selection(vec![track], Some(track));
        app.multi.clear();
        app.razor.clear();
        app.razor_envelopes.clear();
        if let Some(t) = t {
            let bypass = ui.ctx().input(|i| i.modifiers.shift);
            let at = app.snap(t.max(0.0), bypass);
            app.set_cursor(at);
        }
        crate::ui::toolbars::mouse_action(app, ui, "MM_CTX_TRACK_CLK");
    }

    // Empty area below the last track: double-click adds a track, dropped files land here too.
    let used = layout.total() - scroll;
    let empty = Rect::from_min_max(pos2(rows.left(), (rows.top() + used).max(rows.top())), rows.max);
    if empty.height() > 4.0 {
        if n == 0 {
            ui.painter().text(
                empty.center(),
                Align2::CENTER_CENTER,
                "Drop audio files here, or press Ctrl+K and open the demo song",
                theme::regular(13.0),
                TEXT_DIM,
            );
        }
        let resp = ui.interact(empty, Id::unique("empty-rows"), Sense::click());
        if resp.double_clicked() {
            app.add_track();
        }
    }

    handle_drop(app, ui, rows, axis, &row_rect);
}

fn handle_drop(app: &mut ScytheApp, ui: &Ui, rows: Rect, axis: TimeAxis, row_rect: &dyn Fn(usize) -> Rect) {
    let dropped: Vec<std::path::PathBuf> = ui.ctx().input(|i| {
        i.raw.dropped_files.iter().map(|f| f.path().to_owned()).filter(|p| !p.as_os_str().is_empty()).collect()
    });
    let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
    if hovering {
        ui.painter().rect_stroke(rows, CornerRadius::same(12), Stroke::new(2.0, ACCENT), StrokeKind::Inside);
    }
    if dropped.is_empty() {
        return;
    }
    let pos = ui.ctx().input(|i| i.pointer.hover_pos()).unwrap_or(rows.center());
    if app.nam.panel_rect.is_some_and(|r| r.contains(pos)) {
        return;
    }
    let track = (0..app.project.tracks.len()).find(|&i| row_rect(i).contains(pos)).map(|i| app.project.tracks[i].id);
    let (models, media): (Vec<_>, Vec<_>) = dropped.into_iter().partition(|p| crate::nam::is_model_file(p));
    if !models.is_empty() {
        match track.or(app.sel.track) {
            Some(t) => app.drop_nam_files(t, &models),
            None => app.notify("Drop NAM models on a track"),
        }
    }
    if media.is_empty() {
        return;
    }
    let at = if pos.x >= axis.left { app.snap(axis.t(pos.x).max(0.0), false) } else { app.project.cursor };
    app.import_files(media, track, at);
}

/// Perceptual meter position: -60 dB..0 dB mapped linearly in dB.
pub fn meter_fraction(peak: f32) -> f32 {
    if peak <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * peak.log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

#[allow(clippy::too_many_arguments)]
fn draw_item(
    app: &mut ScytheApp,
    ui: &mut Ui,
    painter: &egui::Painter,
    lane: Rect,
    axis: TimeAxis,
    track: TrackId,
    id: ItemId,
    color: Color32,
    dim: bool,
) {
    let Some(item) = app.item_view(id) else { return };
    let x0 = axis.x(item.position);
    let x1 = axis.x(item.end());
    if x1 < lane.left() || x0 > lane.right() {
        return;
    }
    let (top, bottom) = match item.ypos {
        Some((t, h)) if h > 0.0 && h < 1.0 => {
            let y = |f: f64| lane.top() + 2.0 + f as f32 * (lane.height() - 4.0);
            (y(t) + 1.0, y(t + h) - 1.0)
        }
        _ => (lane.top() + 4.0, lane.bottom() - 4.0),
    };
    let outer = Rect::from_min_max(pos2(x0, top), pos2(x1 - 3.0, bottom.max(top + 3.0)));
    let compact = outer.height() < 40.0;
    if outer.width() < 1.0 {
        return;
    }
    let selected = app.is_selected(id);
    let fade = if dim || item.muted { 0.35 } else { 1.0 };
    let bg = with_alpha(color, if selected { 0x3d } else { 0x26 }).gamma_multiply(fade);
    let radius = CornerRadius::same((outer.height() / 2.0).min(10.0) as u8);
    painter.rect_filled(outer, radius, bg);
    if selected {
        painter.rect_stroke(outer, radius, Stroke::new(2.0, ACCENT), StrokeKind::Inside);
    }
    let item_painter = painter.with_clip_rect(outer.intersect(painter.clip_rect()));
    if !compact && item.takes.len() > 1 && outer.width() > 60.0 {
        item_painter.text(
            outer.right_top() + vec2(-8.0, 10.0),
            Align2::RIGHT_CENTER,
            format!("{}/{}", item.active_take + 1, item.takes.len()),
            theme::mono(9.0),
            TEXT_DIM.gamma_multiply(fade),
        );
    }
    if !compact {
        let label = widgets::truncate(ui, item.name(), &theme::semibold(10.0), outer.width() - 16.0);
        item_painter.text(
            outer.left_top() + vec2(8.0, 10.0),
            Align2::LEFT_CENTER,
            label,
            theme::semibold(10.0),
            TEXT.gamma_multiply(fade),
        );
    }

    let wave = if compact {
        outer.shrink2(vec2(3.0, 1.0))
    } else {
        Rect::from_min_max(
            pos2(outer.left() + 6.0, outer.bottom() - 44.0),
            pos2(outer.right() - 6.0, outer.bottom() - 6.0),
        )
    };
    if let Some(take) = item.take() {
        match app.media(take) {
            Some(MediaState::Ready(media)) => {
                let fill = color.gamma_multiply(0.9 * fade);
                let visible = wave.intersect(painter.clip_rect());
                let peaks = media.peaks_ready();
                let place = crate::ui::draw_cache::WavePlace {
                    start: axis.start,
                    pps: axis.pps,
                    left: axis.left,
                    wave,
                    visible,
                    fill,
                    peaks: peaks.is_some(),
                };
                let mesh = app.draw_cache.wave(&item, &media, place, || {
                    let sr = media.sample_rate() as f64;
                    let media_len = media.frames() as f64 / sr;
                    let mut mesh = Mesh::default();
                    let mid = wave.center().y;
                    let half = wave.height() / 2.0;
                    let mut x = visible.left().floor();
                    while let Some(peaks) = peaks
                        && x < visible.right()
                    {
                        let t0 = axis.t(x) - item.position;
                        let t1 = axis.t(x + 1.0) - item.position;
                        let (Some(s0), Some(s1)) = (
                            take.source_time(t0, item.looped, media_len),
                            take.source_time(t1.min(item.length - 1e-9), item.looped, media_len),
                        ) else {
                            x += 1.0;
                            continue;
                        };
                        let (f0, f1) = (s0.min(s1) * sr, s0.max(s1) * sr);
                        let (lo, hi) = peaks.range(f0, f1.max(f0 + 1.0));
                        let g = (item.volume * take.volume) as f32;
                        let top = mid - (hi * g).clamp(-1.0, 1.0) * half;
                        let bottom = mid - (lo * g).clamp(-1.0, 1.0) * half;
                        mesh.add_colored_rect(
                            Rect::from_min_max(pos2(x, top), pos2(x + 1.0, bottom.max(top + 1.0))),
                            fill,
                        );
                        x += 1.0;
                    }
                    mesh
                });
                item_painter.add(Shape::Mesh(mesh));
            }
            Some(MediaState::Failed(_)) => {
                item_painter.text(
                    wave.center(),
                    Align2::CENTER_CENTER,
                    "media offline",
                    theme::regular(11.0),
                    theme::PINK,
                );
            }
            None if matches!(&take.source, scythe_core::Source::Raw(c) if source_kind_is(c, "CLICK")) => {
                let tl = app.project.tempo.timeline();
                let (t0, t1) = (axis.t(wave.left()).max(item.position), axis.t(wave.right()).min(item.end()));
                let color = color.gamma_multiply(fade);
                tl.for_each_beat(t0, t1, |t, down| {
                    let x = axis.x(t);
                    let h = if down { wave.height() } else { wave.height() * 0.5 };
                    item_painter.vline(x, (wave.bottom() - h)..=wave.bottom(), Stroke::new(1.0, color));
                });
            }
            None if app.view.inline_midi.contains(&item.id) => {}
            None if let Some(notes) = app.midi_notes_of(&item) => {
                let area = wave.expand2(vec2(0.0, 10.0));
                let color = color.gamma_multiply(fade);
                let clip = item_painter.clip_rect();
                let place = crate::ui::draw_cache::NotesPlace {
                    start: axis.start,
                    pps: axis.pps,
                    left: axis.left,
                    area,
                    clip,
                    color,
                };
                let mesh = app.draw_cache.notes(id, &notes, place, || midi_mesh(clip, area, axis, &notes, color));
                item_painter.add(Shape::Mesh(mesh));
            }
            None if take.source.file().is_none() => {
                item_painter.text(
                    wave.center(),
                    Align2::CENTER_CENTER,
                    "source not supported yet",
                    theme::regular(11.0),
                    TEXT_DIM,
                );
            }
            None => {
                item_painter.text(wave.center(), Align2::CENTER_CENTER, "loading…", theme::regular(11.0), TEXT_DIM);
            }
        }
    }

    let hit = outer.intersect(painter.clip_rect());
    if hit.width() <= 0.0 || hit.height() <= 0.0 || razor_dragging(ui) || crate::ui::comp::swiping(ui) {
        return;
    }
    let resp = ui.interact(hit, Id::unique(("item", id)), Sense::click_and_drag());
    let selected = app.is_selected(id);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, true, selected, format!("Item {}", item.name()))
    });
    let ctrl = ui.ctx().input(|i| i.modifiers.command);
    if resp.clicked() && ctrl {
        // Ctrl+click adds the item to the selection, or takes it out again.
        if app.is_selected(id) {
            app.multi.remove(&id);
            if app.sel.item == Some(id) {
                app.sel.item = app.multi.iter().next().copied();
            }
        } else {
            if let Some(primary) = app.sel.item {
                app.multi.insert(primary);
            }
            app.multi.insert(id);
            app.sel = Selection { track: Some(track), item: Some(id) };
        }
    } else if resp.clicked() || (resp.drag_started() && !app.is_selected(id)) {
        app.multi.clear();
        app.sel = Selection { track: Some(track), item: Some(id) };
        // Clicking a grouped item selects its whole group, as in REAPER.
        app.multi.extend(app.project.with_groups(&[id]).into_iter().filter(|i| *i != id));
    } else if resp.drag_started() {
        app.sel = Selection { track: Some(track), item: Some(id) };
    }
    if resp.drag_started()
        && let Some(p) = crate::ui::widgets::drag_origin(ui, &resp)
    {
        ui.data_mut(|d| d.insert_temp(Id::unique("item-grab"), axis.t(p.x) - item.position));
    }
    let several = !app.multi.is_empty() && app.is_selected(id);
    if resp.dragged()
        && several
        && let Some(p) = resp.interact_pointer_pos()
    {
        // Moving one of several selected items moves them all in time, each on its own track.
        let grab: f64 = ui.data(|d| d.get_temp(Id::unique("item-grab"))).unwrap_or(0.0);
        let bypass = ui.ctx().input(|i| i.modifiers.shift);
        let new_pos = app.snap((axis.t(p.x) - grab).max(0.0), bypass);
        let items = app.selected_items();
        let earliest = items
            .iter()
            .filter_map(|i| app.project.find_item(*i))
            .map(|(_, it)| it.position)
            .fold(f64::INFINITY, f64::min);
        let delta = (new_pos - item.position).max(-earliest);
        app.gesture("Move items", |proj| {
            proj.move_items(&items, delta);
        });
    }
    if resp.dragged()
        && !several
        && let Some(p) = resp.interact_pointer_pos()
    {
        let grab: f64 = ui.data(|d| d.get_temp(Id::unique("item-grab"))).unwrap_or(0.0);
        let bypass = ui.ctx().input(|i| i.modifiers.shift);
        let new_pos = app.snap((axis.t(p.x) - grab).max(0.0), bypass);
        let dest = track_under(app, ui, p);
        let locked = app.project.position_locked(&item);
        app.gesture("Move item", |proj| {
            if let Some(dest) = dest.filter(|_| !locked) {
                proj.move_item_to_track(id, dest);
            }
            let from = proj.find_item(id).map_or(new_pos, |(_, it)| it.position);
            proj.move_items(&[id], new_pos - from);
        });
        if let Some(dest) = dest {
            app.sel.track = Some(dest);
        }
    }
    if resp.drag_stopped() {
        app.end_gesture();
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    let assigned = resp.double_clicked() && crate::ui::toolbars::mouse_action(app, ui, "MM_CTX_ITEM_DBLCLK");
    if resp.clicked() {
        crate::ui::toolbars::mouse_action(app, ui, "MM_CTX_ITEM_CLK");
    }
    if !assigned && resp.double_clicked() && ui.input(|i| i.modifiers.alt) {
        crate::ui::midi_editor::toggle_inline(app, id);
    } else if !assigned
        && resp.double_clicked()
        && item.take().is_some_and(
            |t| matches!(&t.source, scythe_core::Source::Raw(c) if c.args().first().is_some_and(|k| k == "MIDI")),
        )
    {
        app.view.midi_editor = Some(id);
    }
    if !assigned && resp.double_clicked() {
        app.open_subproject(id);
    }
    let (x, t) = (|t: f64| axis.x(t), |x: f32| axis.t(x));
    crate::ui::editing::item_badges(&item_painter, outer, &item);
    crate::ui::editing::draw_preview(app, &item_painter, outer, item.id, &x);
    crate::ui::stretch_markers::show(app, ui, &item_painter, outer, (&x, &t), track, &item);
    item_handles(app, ui, &item_painter, outer, axis, track, &item);
    if app.view.inline_midi.contains(&item.id) {
        crate::ui::midi_editor::inline_editor(app, ui, wave.intersect(outer), item.id, &x, &t);
    }
}

#[derive(Clone, Copy)]
enum ItemHandle {
    TrimStart,
    TrimEnd,
    FadeIn,
    FadeOut,
}

/// Fade curves plus the edge and fade handles of an item. Registered after the item body, so
/// they win over the move gesture where they overlap.
fn item_handles(
    app: &mut ScytheApp,
    ui: &mut Ui,
    painter: &egui::Painter,
    outer: Rect,
    axis: TimeAxis,
    track: TrackId,
    item: &scythe_core::Item,
) {
    let id = item.id;
    let fade_in_px = (item.fade_in.effective_length() * axis.pps) as f32;
    let fade_out_px = (item.fade_out.effective_length() * axis.pps) as f32;
    let curve_color = with_alpha(TEXT, 140);
    for (fade, px, out) in [(item.fade_in, fade_in_px, false), (item.fade_out, fade_out_px, true)] {
        if px < 3.0 {
            continue;
        }
        let steps = (px / 3.0).ceil().max(2.0) as usize;
        let pts: Vec<Pos2> = (0..=steps)
            .map(|s| {
                let f = s as f32 / steps as f32;
                let x = if out { outer.right() - px + f * px } else { outer.left() + f * px };
                let progress = if out { 1.0 - f } else { f };
                let g = if out { fade.out_gain(progress as f64) } else { fade.gain(progress as f64) } as f32;
                pos2(x, outer.bottom() - g * outer.height())
            })
            .collect();
        let mut shade = Mesh::default();
        for w in pts.windows(2) {
            let r = Rect::from_min_max(pos2(w[0].x, outer.top()), pos2(w[1].x, w[0].y.min(w[1].y)));
            shade.add_colored_rect(r, with_alpha(BG, 90));
        }
        painter.add(Shape::mesh(shade));
        painter.add(Shape::line(pts, Stroke::new(1.0, curve_color)));
    }
    if outer.width() < 24.0 {
        return;
    }

    let edge = 6.0;
    let full = outer.height() >= 40.0;
    let below_label = if full { 16.0 } else { 0.0 };
    let handles = [
        (
            ItemHandle::TrimStart,
            Rect::from_min_max(outer.left_top() + vec2(0.0, below_label), pos2(outer.left() + edge, outer.bottom())),
        ),
        (
            ItemHandle::TrimEnd,
            Rect::from_min_max(pos2(outer.right() - edge, outer.top() + below_label), outer.right_bottom()),
        ),
        (
            ItemHandle::FadeIn,
            Rect::from_center_size(pos2(outer.left() + fade_in_px, outer.top() + 4.0), vec2(12.0, 12.0)),
        ),
        (
            ItemHandle::FadeOut,
            Rect::from_center_size(pos2(outer.right() - fade_out_px, outer.top() + 4.0), vec2(12.0, 12.0)),
        ),
    ];
    let (edges_locked, fades_locked) = (app.project.edges_locked(item), app.project.fades_locked(item));
    for (i, (kind, rect)) in handles.into_iter().enumerate() {
        if !full && matches!(kind, ItemHandle::FadeIn | ItemHandle::FadeOut) {
            continue;
        }
        let fade = matches!(kind, ItemHandle::FadeIn | ItemHandle::FadeOut);
        if (fade && fades_locked) || (!fade && edges_locked) {
            continue;
        }
        let hit = rect.intersect(painter.clip_rect());
        if hit.width() <= 0.0 || hit.height() <= 0.0 {
            continue;
        }
        let resp = ui.interact(hit, Id::unique(("item-handle", id, i)), Sense::drag());
        let hot = resp.hovered() || resp.dragged();
        if hot {
            let icon = match kind {
                ItemHandle::TrimStart | ItemHandle::TrimEnd => egui::CursorIcon::ResizeHorizontal,
                _ => egui::CursorIcon::ResizeColumn,
            };
            ui.ctx().set_cursor_icon(icon);
        }
        if matches!(kind, ItemHandle::FadeIn | ItemHandle::FadeOut) {
            painter.circle_filled(
                rect.center() + vec2(0.0, 4.0),
                if hot { 4.5 } else { 3.0 },
                if hot { ACCENT } else { curve_color },
            );
        }
        if resp.drag_started() {
            app.sel = Selection { track: Some(track), item: Some(id) };
        }
        if resp.dragged()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let bypass = ui.ctx().input(|i| i.modifiers.shift);
            let t = axis.t(p.x).max(0.0);
            let snapped = app.snap(t, bypass);
            let label = match kind {
                ItemHandle::TrimStart | ItemHandle::TrimEnd => "Trim item",
                _ => "Change fade",
            };
            app.gesture(label, |proj| {
                let Some(it) = proj.tracks.iter_mut().find_map(|t| t.item_mut(id)) else { return };
                match kind {
                    ItemHandle::TrimStart => it.trim_start(snapped),
                    ItemHandle::TrimEnd => it.trim_end(snapped),
                    ItemHandle::FadeIn => {
                        it.fade_in.length = (t - it.position).clamp(0.0, it.length - it.fade_out.length.min(it.length));
                        it.fade_in.auto_length = 0.0;
                    }
                    ItemHandle::FadeOut => {
                        it.fade_out.length = (it.end() - t).clamp(0.0, it.length - it.fade_in.length.min(it.length));
                        it.fade_out.auto_length = 0.0;
                    }
                }
            });
        }
        if resp.drag_stopped() {
            app.end_gesture();
        }
    }
}

fn track_under(app: &ScytheApp, ui: &Ui, p: Pos2) -> Option<TrackId> {
    // Lanes register an interact rect per track; reuse their ids to find the one under `p`.
    app.project.tracks.iter().find_map(|t| {
        let r = ui.ctx().read_response(Id::unique(("lane", t.id)))?.rect;
        (p.y >= r.top() && p.y <= r.bottom()).then_some(t.id)
    })
}

pub(super) fn envelope_color(kind: EnvelopeKind) -> Color32 {
    match kind {
        EnvelopeKind::Volume | EnvelopeKind::VolumePreFx => theme::GREEN,
        EnvelopeKind::Trim => theme::YELLOW,
        EnvelopeKind::Pan | EnvelopeKind::DualPanLeft | EnvelopeKind::DualPanRight => theme::ORANGE,
        EnvelopeKind::Width => theme::YELLOW,
        EnvelopeKind::Mute => theme::PINK,
        EnvelopeKind::Pitch => theme::TEXT_MID,
    }
}

/// Vertical position of an envelope value within the lane, 0 at the bottom and 1 at the top.
pub(super) fn envelope_y_fraction(kind: EnvelopeKind, value: f64) -> f32 {
    match kind {
        EnvelopeKind::Volume | EnvelopeKind::VolumePreFx | EnvelopeKind::Trim => {
            crate::ui::mixer::fader_position(value)
        }
        EnvelopeKind::Pan | EnvelopeKind::Width | EnvelopeKind::DualPanLeft | EnvelopeKind::DualPanRight => {
            ((value + 1.0) * 0.5) as f32
        }
        EnvelopeKind::Mute => value as f32,
        EnvelopeKind::Pitch => ((value + 24.0) / 48.0) as f32,
    }
}

pub(super) fn envelope_value(kind: EnvelopeKind, fraction: f32) -> f64 {
    let f = fraction.clamp(0.0, 1.0);
    match kind {
        EnvelopeKind::Volume | EnvelopeKind::VolumePreFx | EnvelopeKind::Trim => crate::ui::mixer::fader_gain(f),
        EnvelopeKind::Pan | EnvelopeKind::Width | EnvelopeKind::DualPanLeft | EnvelopeKind::DualPanRight => {
            (f as f64 * 2.0 - 1.0).clamp(-1.0, 1.0)
        }
        EnvelopeKind::Mute => (f >= 0.5) as u8 as f64,
        EnvelopeKind::Pitch => f as f64 * 48.0 - 24.0,
    }
}

pub(super) fn format_envelope_value(kind: EnvelopeKind, value: f64) -> String {
    match kind {
        EnvelopeKind::Volume | EnvelopeKind::VolumePreFx | EnvelopeKind::Trim => format!("{} dB", format_db(value)),
        EnvelopeKind::Pan | EnvelopeKind::DualPanLeft | EnvelopeKind::DualPanRight => {
            scythe_core::units::format_pan(-value)
        }
        EnvelopeKind::Width => format!("{:.0}%", value * 100.0),
        EnvelopeKind::Mute => if value >= 0.5 { "on" } else { "muted" }.to_owned(),
        EnvelopeKind::Pitch => format!("{value:+.2} st"),
    }
}

/// Draws the visible envelopes of a track over its lane and handles point editing: drag a point
/// to move it, right-click to delete it, double-click near the curve to add one.
fn envelopes(app: &mut ScytheApp, ui: &mut Ui, painter: &egui::Painter, lane: Rect, axis: TimeAxis, track_id: TrackId) {
    let Some(track) = app.project.track(track_id) else { return };
    let envs: Vec<_> = track.envelopes.iter().filter(|e| e.visible && !e.points.is_empty()).cloned().collect();
    if envs.is_empty() {
        return;
    }
    let area = lane.shrink2(vec2(0.0, 8.0));
    let y_of = |kind, v| area.bottom() - envelope_y_fraction(kind, v) * area.height();
    let pointer = ui.ctx().pointer_hover_pos();
    for env in &envs {
        let color = envelope_color(env.kind);
        let alpha = if env.active { 255 } else { 110 };
        let stroke = Stroke::new(1.5, with_alpha(color, alpha));
        let place = crate::ui::draw_cache::LinePlace {
            start: axis.start,
            pps: axis.pps,
            left: axis.left,
            lane,
            clip: painter.clip_rect(),
            stroke,
        };
        let shape = app.draw_cache.envelope_line(track_id, env, place, || {
            let mut line = Vec::new();
            let mut x = lane.left().max(painter.clip_rect().left());
            let right = lane.right().min(painter.clip_rect().right());
            while x <= right {
                if let Some(v) = env.value_at(axis.t(x)) {
                    line.push(pos2(x, y_of(env.kind, v)));
                }
                x += 2.0;
            }
            Shape::line(line, stroke)
        });
        painter.add(shape);

        for (i, p) in env.points.iter().enumerate() {
            let c = pos2(axis.x(p.time), y_of(env.kind, p.value));
            if !lane.contains(pos2(c.x, lane.center().y)) {
                continue;
            }
            let handle = Rect::from_center_size(c, vec2(12.0, 12.0));
            let id = Id::unique(("env-point", track_id, env.kind.chunk_name(), i));
            let resp = ui.interact(handle, id, Sense::click_and_drag());
            let hot = resp.hovered() || resp.dragged();
            painter.circle_filled(c, if hot { 5.0 } else { 3.5 }, with_alpha(color, alpha));
            if hot {
                painter.text(
                    c + vec2(8.0, -10.0),
                    Align2::LEFT_BOTTOM,
                    format_envelope_value(env.kind, p.value),
                    theme::mono(10.0),
                    TEXT,
                );
            }
            if resp.dragged()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let bypass = ui.ctx().input(|inp| inp.modifiers.shift);
                let prev = i.checked_sub(1).map(|j| env.points[j].time);
                let next = env.points.get(i + 1).map(|q| q.time);
                let t = app.snap(axis.t(pos.x).max(0.0), bypass).clamp(prev.unwrap_or(0.0), next.unwrap_or(f64::MAX));
                let v = envelope_value(env.kind, (area.bottom() - pos.y) / area.height());
                let kind = env.kind;
                app.gesture("Move envelope point", |p| {
                    let pt = &mut p.track_mut(track_id).unwrap().envelope_mut(kind).points[i];
                    pt.time = t;
                    pt.value = v;
                });
            }
            if resp.drag_stopped() {
                app.end_gesture();
            }
            if resp.secondary_clicked() {
                let kind = env.kind;
                app.edit("Delete envelope point", |p| {
                    p.track_mut(track_id).unwrap().envelope_mut(kind).points.remove(i);
                });
                return;
            }
        }
    }

    let double = ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
    if double
        && let Some(pos) = pointer
        && area.expand(6.0).contains(pos)
    {
        let t = axis.t(pos.x).max(0.0);
        let near = envs.iter().find(|e| e.value_at(t).is_some_and(|v| (y_of(e.kind, v) - pos.y).abs() < 8.0));
        if let Some(env) = near {
            let kind = env.kind;
            let bypass = ui.ctx().input(|i| i.modifiers.shift);
            let t = app.snap(t, bypass);
            let v = env.value_at(t).unwrap_or(kind.neutral());
            app.edit("Add envelope point", |p| {
                let e = p.track_mut(track_id).unwrap().envelope_mut(kind);
                e.points.push(scythe_core::EnvPoint::new(t, v));
                e.sort();
            });
        }
    }
}

/// Notes as a compact piano roll scaled to the item's pitch range.
fn midi_mesh(
    visible: Rect,
    area: Rect,
    axis: TimeAxis,
    notes: &[scythe_core::midi::TimedNote],
    color: Color32,
) -> Mesh {
    let mut mesh = Mesh::default();
    let Some(lo) = notes.iter().map(|n| n.key).min() else { return mesh };
    let hi = notes.iter().map(|n| n.key).max().unwrap_or(lo);
    let rows = (hi - lo) as f32 + 1.0;
    let h = (area.height() / rows).clamp(1.5, 6.0);
    let span = area.height() - h;
    for n in notes {
        let (x0, x1) = (axis.x(n.start), axis.x(n.end).max(axis.x(n.start) + 2.0));
        if x1 < visible.left() || x0 > visible.right() {
            continue;
        }
        let y = area.bottom() - h - if rows > 1.0 { (n.key - lo) as f32 / (rows - 1.0) * span } else { span / 2.0 };
        let alpha = 0.45 + 0.55 * n.velocity as f32 / 127.0;
        mesh.add_colored_rect(Rect::from_min_size(pos2(x0, y), vec2(x1 - x0, h)), color.gamma_multiply(alpha));
    }
    mesh
}

/// Swatches offered for track colours: the redesign palette and a few muted variants.
const SWATCHES: [u32; 12] = [
    0x66d9ef, 0xa6e22e, 0xe6db74, 0xfd971f, 0xf92672, 0xae81ff, 0x4f9fb0, 0x7fa83a, 0xb8a955, 0xc4762a, 0xb8325f,
    0x8565c4,
];

/// Floating palette for the track whose colour dot was clicked.
pub fn color_picker(app: &mut ScytheApp, ui: &mut Ui) {
    let Some((track_id, anchor, just_opened)) = app.view.color_picker else { return };
    let area =
        egui::Area::new(Id::unique("color-picker")).order(egui::Order::Foreground).fixed_pos(anchor + vec2(10.0, 8.0));
    let resp = area.show(ui.ctx(), |ui| {
        let size = vec2(6.0 * 26.0 + 16.0, 3.0 * 26.0 + 16.0);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        ui.painter().rect_filled(rect, CornerRadius::same(12), RAISED_HI);
        for (k, hex) in SWATCHES.iter().map(Some).chain([None]).enumerate() {
            let cell = Rect::from_min_size(
                rect.min + vec2(8.0 + (k % 6) as f32 * 26.0, 8.0 + (k / 6) as f32 * 26.0),
                vec2(22.0, 22.0),
            );
            let r = ui.interact(cell, Id::unique(("swatch", k)), Sense::click());
            let c = hex.map(|h| scythe_core::Color::from_hex(*h));
            match c {
                Some(c) => {
                    ui.painter().circle_filled(
                        cell.center(),
                        if r.hovered() { 10.0 } else { 8.0 },
                        Color32::from_rgb(c.r, c.g, c.b),
                    );
                }
                None => {
                    ui.painter().circle_stroke(cell.center(), 8.0, Stroke::new(1.5, TEXT_DIM));
                    ui.painter().line_segment(
                        [cell.left_bottom() + vec2(5.0, -5.0), cell.right_top() + vec2(-5.0, 5.0)],
                        Stroke::new(1.5, TEXT_DIM),
                    );
                }
            }
            if r.clicked() {
                app.edit("Track colour", |p| {
                    if let Some(t) = p.track_mut(track_id) {
                        t.color = c;
                    }
                });
                app.view.color_picker = None;
            }
        }
    });
    if just_opened {
        app.view.color_picker = app.view.color_picker.map(|(t, p, _)| (t, p, false));
    } else if resp.response.clicked_elsewhere() {
        app.view.color_picker = None;
    }
}

/// Where dragged tracks would land with the pointer `y` from the top of the track list: below
/// the last track they go to the end, at the top level.
fn drop_under(app: &ScytheApp, layout: &RowLayout, y: f32, moving: &[usize]) -> Option<scythe_core::folders::Drop> {
    let n = app.project.tracks.len();
    let last = (0..n).rev().find(|&k| layout.heights[k] > 0.0)?;
    if y > layout.tops[last] + layout.heights[last] + ROW_GAP / 2.0 {
        let (min, _) = app.project.drop_levels(moving, n);
        return Some(scythe_core::folders::Drop { before: n, level: min });
    }
    let i = layout.index_at(y.max(0.0));
    let frac = ((y - layout.tops[i]) / layout.heights[i]).clamp(0.0, 1.0);
    app.project.drop_at(moving, i, frac)
}

/// A fixed-lane track's lanes: a line between each two over the header and the lanes, and in
/// the header a button per lane with its name, lit while the lane plays. A click plays only
/// that lane (REAPER's lane solo); Ctrl+click adds it to the lanes that play or takes it out.
fn fixed_lanes(
    app: &mut ScytheApp,
    ui: &mut Ui,
    clip: &egui::Painter,
    head: Rect,
    lane: Rect,
    rows: Rect,
    track: &scythe_core::Track,
) {
    let n = track.lane_count();
    let y = |f: f32| head.top() + 2.0 + f * (head.height() - 4.0);
    let comp = track.comp_lane();
    for k in 0..n {
        let band = Rect::from_x_y_ranges(head.x_range(), y(k as f32 / n as f32)..=y((k + 1) as f32 / n as f32));
        if k > 0 {
            let stroke = Stroke::new(1.0, with_alpha(TEXT_DIM, 70));
            clip.hline((head.left() + 10.0)..=(head.right() - 10.0), band.top(), stroke);
            clip.hline(lane.x_range(), band.top(), stroke);
        }
        let name = track.lane_names.get(k).cloned().unwrap_or_else(|| (k + 1).to_string());
        let w = (widgets::text_width(ui, &name, theme::mono(10.0)) + 14.0).clamp(26.0, 90.0);
        let h = band.height().min(18.0);
        let r = Rect::from_min_size(pos2(head.right() - 10.0 - w, band.center().y - h / 2.0), vec2(w, h));
        if !rows.contains_rect(r) || band.height() < 14.0 {
            continue;
        }
        let plays = track.lane_plays(k);
        let (bg, fg) = match (plays, comp == Some(k)) {
            (true, true) => (theme::PINK, BG),
            (true, false) => (ACCENT, BG),
            (false, _) => (BG, TEXT_DIM),
        };
        let shown = widgets::truncate(ui, &name, &theme::mono(10.0), w - 8.0);
        let resp = text_pill(ui, r, &shown, theme::mono(10.0), bg, fg).on_hover_text(format!(
            "Lane {name}{}: click to play only this lane, Ctrl+click to add or take it out",
            if comp == Some(k) { " (comp)" } else { "" }
        ));
        if resp.clicked() {
            let add = ui.input(|i| i.modifiers.command);
            let id = track.id;
            let mut lanes = track.playing_lanes();
            if add {
                if let Some(i) = lanes.iter().position(|&l| l == k) {
                    lanes.remove(i);
                } else {
                    lanes.push(k);
                }
            } else {
                lanes = vec![k];
            }
            app.edit("Play lanes", move |p| {
                if let Some(t) = p.track_mut(id) {
                    t.play_lanes(lanes.clone());
                }
            });
        }
    }
}

/// Whether the source `chunk` is of `kind` (`SOURCE MIDI`), without tokenizing its header
/// unless it is quoted.
fn source_kind_is(chunk: &scythe_core::rpp::Chunk, kind: &str) -> bool {
    if chunk.header.contains(['"', '\'', '`']) {
        return chunk.args().first().is_some_and(|k| k == kind);
    }
    chunk.header.split_whitespace().nth(1) == Some(kind)
}
