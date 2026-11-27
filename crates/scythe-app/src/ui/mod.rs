pub mod actions;
pub mod agents;
mod arrange;
pub mod audio_device;
pub mod bay;
pub mod channels;
mod comp;
pub mod draw_cache;
pub mod editing;
mod envelope_lanes;
pub mod explorer;
pub mod folders;
pub mod fx_editor;
pub mod gfx_view;
pub mod groups;
mod inspector;
pub mod midi_devices;
pub mod midi_editor;
mod mixer;
pub mod modulation;
pub mod monitor;
pub mod nam;
pub mod performance;
pub mod recording;
pub mod regions;
pub mod rig;
mod setlist;
mod stretch_markers;
pub mod surfaces;
pub mod theme_editor;
pub mod toolbars;
pub mod widgets;
pub mod window;

use egui::{Align2, CornerRadius, Rect, Sense, Ui, pos2, vec2};
use scythe_core::tempo::format_time;

use crate::app::ScytheApp;
use crate::palette::{self, Action};
use crate::theme::{self, ACCENT, BG, PANEL, RAISED, RAISED_HI, TEXT, TEXT_DIM, TEXT_MID};
use widgets::{Icon, icon_button, label_pill, paint_icon, rail_button};

pub const GAP: f32 = 10.0;
/// Time between frames while the playhead or meters move: 30 frames a second, whatever the
/// display's refresh rate. Drawing at a 144 Hz display's rate took most of a core.
pub const MOVING_FRAME: std::time::Duration = std::time::Duration::from_millis(33);
/// Time between frames while nothing moves but something may start to without input: an armed
/// track's input meter, a device opening, media loading.
pub const IDLE_FRAME: std::time::Duration = std::time::Duration::from_millis(250);
/// Time between frames while nothing moves and nothing is listening: what changes then (the
/// pump, the control API, peaks and media finishing) wakes the window itself.
pub const QUIET_FRAME: std::time::Duration = std::time::Duration::from_secs(1);
const HEADER_H: f32 = 56.0;
const RAIL_W: f32 = 56.0;
const INSPECTOR_W: f32 = 300.0;
const MIXER_H: f32 = 236.0;
const MIDI_H: f32 = 440.0;
const ENVELOPES_H: f32 = 300.0;
const SEARCH_W: f32 = 216.0;
const TABS_H: f32 = 30.0;

/// One window frame after the session was polled: meters, editors, automation, the running
/// script, shortcuts and the whole UI.
pub fn frame(app: &mut ScytheApp, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    app.update_meters();
    app.draw_cache.begin_frame();
    app.tick_editors();
    app.tick_automation();
    app.tick_script();
    window::begin_frame(&ctx);
    palette::handle_shortcuts(app, &ctx);
    root(app, ui);
    window::end_frame(&ctx);
    theme::recolor(&ctx, &app.session.theme);
}

pub fn root(app: &mut ScytheApp, ui: &mut Ui) {
    let full = ui.max_rect();
    ui.painter().rect_filled(full, CornerRadius::ZERO, BG);
    let area = full.shrink(GAP);

    let header = Rect::from_min_size(area.min, vec2(area.width(), HEADER_H));
    top_bar(app, ui, header);

    let mut top = header.bottom() + GAP;
    if app.view.main_toolbar {
        let strip = Rect::from_min_size(pos2(area.left(), top), vec2(area.width(), toolbars::STRIP_H));
        toolbars::main_strip(app, ui, strip);
        top = strip.bottom() + GAP;
    }
    if app.tab_count() > 1 {
        let strip = Rect::from_min_size(pos2(area.left(), top), vec2(area.width(), TABS_H));
        project_tabs(app, ui, strip);
        top = strip.bottom() + GAP;
    }
    let body = Rect::from_min_max(pos2(area.left(), top), area.max);
    let show_inspector = body.width() > 980.0;
    let rail = Rect::from_min_size(body.min, vec2(RAIL_W, 8.0 + 9.0 * 48.0 + 1.0 + 8.0));
    nav_rail(app, ui, rail);

    if app.view.setlist {
        let page = Rect::from_min_max(pos2(rail.right() + GAP, body.top()), body.max);
        setlist::show(app, ui, page);
        finish(app, ui, full);
        return;
    }

    let main_right = if show_inspector { body.right() - INSPECTOR_W - GAP } else { body.right() };
    let main = Rect::from_min_max(pos2(rail.right() + GAP, body.top()), pos2(main_right, body.bottom()));
    let editor = app.view.midi_editor;
    let envelopes = editor.is_none() && app.view.envelope_lanes;
    let dock_h = if editor.is_some() {
        MIDI_H
    } else if envelopes {
        ENVELOPES_H
    } else {
        MIXER_H
    };
    let docked = app.view.show_mixer || editor.is_some() || envelopes;
    let (arrange_rect, mixer_rect) = if docked && main.height() > dock_h + 260.0 {
        let split = main.bottom() - dock_h;
        (
            Rect::from_min_max(main.min, pos2(main.right(), split - GAP)),
            Some(Rect::from_min_max(pos2(main.left(), split), main.max)),
        )
    } else {
        (main, None)
    };
    if app.view.monitor_page {
        monitor::show(app, ui, main);
    } else {
        arrange::show(app, ui, arrange_rect);
        match (mixer_rect, editor) {
            (Some(r), Some(item)) => midi_editor::show(app, ui, r, item),
            (Some(r), None) if envelopes => envelope_lanes::show(app, ui, r),
            (Some(r), None) => mixer::show(app, ui, r),
            _ => {}
        }
    }
    if show_inspector {
        let r = Rect::from_min_max(pos2(body.right() - INSPECTOR_W, body.top()), body.max);
        inspector::show(app, ui, r);
    }

    finish(app, ui, full);
}

/// The project tabs, shown while more than one project is open: a click switches, the cross
/// closes, the plus opens a new tab.
fn project_tabs(app: &mut ScytheApp, ui: &mut Ui, rect: Rect) {
    let font = theme::regular(13.0);
    let mut x = rect.left();
    let mut action = None;
    for tab in app.tabs() {
        let label = if tab.dirty { format!("{} *", tab.name) } else { tab.name.clone() };
        let label = widgets::truncate(ui, &label, &font, 180.0);
        let w = widgets::text_width(ui, &label, font.clone()) + 48.0;
        let r = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
        let (bg, fg) = if tab.active { (RAISED_HI, TEXT) } else { (PANEL, TEXT_DIM) };
        let tip = tab.path.as_ref().map_or_else(|| "Not saved yet".to_owned(), |p| p.display().to_string());
        let body = Rect::from_min_max(r.min, pos2(r.right() - 24.0, r.bottom()));
        let resp = ui.interact(body, egui::Id::unique(("project_tab", tab.index)), Sense::click()).on_hover_text(tip);
        resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Tab, true, tab.active, format!("Project tab {}", tab.name))
        });
        ui.painter().rect_filled(r, CornerRadius::same(8), if resp.hovered() { RAISED } else { bg });
        if tab.active {
            let bar = Rect::from_min_size(pos2(r.left() + 8.0, r.bottom() - 3.0), vec2(w - 16.0, 2.0));
            ui.painter().rect_filled(bar, CornerRadius::same(1), ACCENT);
        }
        ui.painter().text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, label, font.clone(), fg);
        let close = Rect::from_center_size(pos2(r.right() - 14.0, r.center().y), vec2(18.0, 18.0));
        if icon_button(ui, close, Icon::Close, egui::Color32::TRANSPARENT, TEXT_DIM, 12.0, "Close tab").clicked() {
            action = Some((tab.index, true));
        } else if resp.clicked() {
            action = Some((tab.index, false));
        }
        x = r.right() + 6.0;
    }
    let plus = Rect::from_min_size(pos2(x, rect.top()), vec2(rect.height(), rect.height()));
    if icon_button(ui, plus, Icon::Plus, PANEL, TEXT_MID, 14.0, "New project tab").clicked() {
        app.new_tab();
    }
    match action {
        Some((i, true)) => app.close_tab(i),
        Some((i, false)) => app.switch_tab(i),
        None => {}
    }
}

/// Windows and overlays drawn over every page.
fn finish(app: &mut ScytheApp, ui: &mut Ui, full: Rect) {
    gfx_view::show(app, ui);
    nam::show(app, ui);
    fx_editor::show(app, ui);
    fx_editor::scythe_eq::instances_window(app, ui);
    arrange::color_picker(app, ui);
    toast(app, ui, full);
    script_console(app, ui);
    surfaces::show(app, ui);
    modulation::show(app, ui);
    midi_devices::show(app, ui);
    audio_device::show(app, ui);
    agents::show(app, ui);
    monitor::wizards(app, ui);
    groups::show(app, ui);
    regions::show(app, ui);
    performance::show(app, ui);
    explorer::show(app, ui);
    bay::show(app, ui);
    theme_editor::show(app, ui);
    editing::show(app, ui);
    toolbars::floating(app, ui);
    toolbars::editor(app, ui);
    toolbars::mouse_editor(app, ui);
    actions::show(app, ui);
    palette::show(app, ui);
}

fn top_bar(app: &mut ScytheApp, ui: &mut Ui, rect: Rect) {
    let painter = ui.painter().clone();
    let cy = rect.center().y;

    // REAPER 7.73 titles an unsaved project "[unsaved project]".
    let title = if app.project.path.is_some() { app.project.name() } else { "[unsaved project]".to_owned() };
    let mut sub = app.saved_label();
    if app.media_loading() {
        sub.push_str(" · loading media…");
    }
    if let Some(busy) = &app.busy {
        sub = busy.clone();
    }
    let title_w = 52.0
        + widgets::text_width(ui, &title, theme::semibold(15.0)).max(widgets::text_width(
            ui,
            &sub,
            theme::regular(12.0),
        ));

    // Transport group: centred, but it gives up the clock details before it covers the title.
    let pos = app.position();
    let tempo = app.project.tempo.clone();
    let bb = tempo.format_bar_beat(pos);
    let time = format_time(pos);
    let bpm = format!("{} bpm", trim_float((tempo.bpm_at(pos) * 100.0).round() / 100.0));
    let (num, denom) = tempo.time_sig_at(pos);
    let sig = format!("{num}/{denom}");
    let bb_w = widgets::text_width(ui, &bb, theme::mono(20.0)).max(92.0);
    let time_w = widgets::text_width(ui, &time, theme::mono(12.0));
    let bpm_w = widgets::text_width(ui, &bpm, theme::mono(12.0)) + 20.0;
    let sig_w = widgets::text_width(ui, &sig, theme::mono(12.0)) + 20.0;
    let buttons_w = 6.0 + 40.0 * 2.0 + 52.0 + 40.0 * 2.0 + 6.0 * 4.0 + 13.0 + 16.0 + bb_w + 10.0;
    let full_w = buttons_w + time_w + 8.0 + bpm_w + sig_w + 32.0 + 4.0 * 2.0 + 10.0;
    let compact_w = buttons_w + bpm_w + 10.0;
    let room = rect.width() - title_w - GAP;
    let compact = full_w > room;
    let show_title = compact_w <= room;
    let width = if compact { compact_w } else { full_w };
    let left_limit = if show_title { rect.left() + title_w + GAP } else { rect.left() };
    // Keep the action search visible: slide the group left of centre when it would cover it.
    let right_limit = rect.right() - SEARCH_W - GAP;
    let left = (rect.center().x - width / 2.0).min(right_limit - width).max(left_limit);
    let group = Rect::from_min_size(pos2(left, cy - 28.0), vec2(width, 56.0));

    if show_title {
        let logo = Rect::from_center_size(pos2(rect.left() + 20.0, cy), vec2(40.0, 40.0));
        widgets::paint_logo(ui, logo);
        painter.text(pos2(logo.right() + 12.0, cy - 9.0), Align2::LEFT_CENTER, &title, theme::semibold(15.0), TEXT);
        painter.text(pos2(logo.right() + 12.0, cy + 10.0), Align2::LEFT_CENTER, &sub, theme::regular(12.0), TEXT_DIM);
        agents::dot_beside(app, ui, logo, title_w, group.left());
    }
    painter.rect_filled(group, CornerRadius::same(255), PANEL);
    let mut x = group.left() + 6.0;
    let mut slot = |w: f32, h: f32| {
        let r = Rect::from_min_size(pos2(x, cy - h / 2.0), vec2(w, h));
        x += w + 6.0;
        r
    };
    let transparent = egui::Color32::TRANSPARENT;
    if icon_button(ui, slot(40.0, 40.0), Icon::GoStart, transparent, TEXT_MID, 18.0, "Go to start (Home)").clicked() {
        app.go_to_start();
    }
    if icon_button(ui, slot(40.0, 40.0), Icon::Stop, transparent, TEXT_MID, 15.0, "Stop (Esc)").clicked() {
        app.stop();
    }
    let playing = app.is_playing();
    let (icon, tip) = if playing { (Icon::Pause, "Pause (Space)") } else { (Icon::Play, "Play (Space)") };
    if icon_button(ui, slot(52.0, 44.0), icon, ACCENT, BG, 18.0, tip).clicked() {
        app.toggle_play();
    }
    let rec_bg = if app.is_recording() { theme::ARM_BG } else { transparent };
    if icon_button(ui, slot(40.0, 40.0), Icon::Record, rec_bg, theme::PINK, 14.0, "Record armed tracks (Ctrl+R)")
        .clicked()
    {
        app.toggle_record();
    }
    let looping = app.project.loop_enabled;
    let (bg, fg) = if looping { (RAISED_HI, ACCENT) } else { (transparent, TEXT_MID) };
    if icon_button(ui, slot(40.0, 40.0), Icon::Loop, bg, fg, 18.0, "Toggle repeat (R)").clicked() {
        app.toggle_loop();
    }
    let sep = slot(1.0, 24.0);
    painter.rect_filled(sep.expand2(vec2(0.0, 0.0)), CornerRadius::ZERO, RAISED_HI);
    x += 8.0;
    painter.text(pos2(x, cy), Align2::LEFT_CENTER, &bb, theme::mono(20.0), TEXT);
    x += bb_w + 10.0;
    if !compact {
        painter.text(pos2(x, cy + 2.0), Align2::LEFT_CENTER, &time, theme::mono(12.0), TEXT_DIM);
        x += time_w + 8.0;
    }
    let bpm_rect = Rect::from_min_size(pos2(x, cy - 14.0), vec2(bpm_w, 28.0));
    label_pill(ui, bpm_rect, &bpm, RAISED, TEXT);
    tempo_drag(app, ui, bpm_rect);
    x += bpm_w + 4.0;
    if !compact {
        label_pill(ui, Rect::from_min_size(pos2(x, cy - 14.0), vec2(sig_w, 28.0)), &sig, RAISED, TEXT);
        x += sig_w + 4.0;
        let metro = Rect::from_min_size(pos2(x, cy - 16.0), vec2(32.0, 32.0));
        let fg = if app.metronome() { ACCENT } else { TEXT_DIM };
        let tip = "Metronome (right-click for count-in, level and output)";
        let resp = icon_button(ui, metro, Icon::Metronome, RAISED, fg, 16.0, tip);
        if resp.clicked() {
            app.toggle_metronome();
        }
        resp.context_menu(|ui| metronome_menu(app, ui));
    }

    // Status + action search, right aligned.
    let info = app.engine.info();
    let load = app.engine.transport().load();
    let rate = if info.sample_rate.is_multiple_of(1000) {
        format!("{}k", info.sample_rate / 1000)
    } else {
        format!("{:.1}k", info.sample_rate as f32 / 1000.0)
    };
    let block = info.block_size.map_or("auto".to_owned(), |b| b.to_string());
    let health = app.engine.health();
    let latency = audio_device::latency_lines(&health);
    let block = match &latency {
        Some((figure, _)) => format!("{block} {figure}"),
        None => block,
    };
    let status = match (app.opening_devices(), health.xruns) {
        (Some(r), _) => format!("Opening {}…", r.output.as_deref().or(r.host.as_deref()).unwrap_or("audio device")),
        (None, 0) => format!("{rate} · {block} · CPU {:.0}%", load * 100.0),
        (None, n) => format!("{rate} · {block} · CPU {:.0}% · {n} xruns", load * 100.0),
    };
    let ok = info.fallback_reason.is_none();
    let search_w = SEARCH_W;
    let search = Rect::from_min_size(pos2(rect.right() - search_w, cy - 20.0), vec2(search_w, 40.0));
    let status_w = widgets::text_width(ui, &status, theme::mono(11.0)) + 38.0;
    let status_rect = Rect::from_min_size(pos2(search.left() - 8.0 - status_w, cy - 16.0), vec2(status_w, 32.0));
    if status_rect.left() > group.right() + GAP {
        painter.rect_filled(status_rect, CornerRadius::same(255), PANEL);
        painter.circle_filled(
            status_rect.left_center() + vec2(15.0, 0.0),
            3.0,
            if ok { theme::GREEN } else { theme::YELLOW },
        );
        painter.text(
            status_rect.left_center() + vec2(25.0, 0.0),
            Align2::LEFT_CENTER,
            &status,
            theme::mono(11.0),
            TEXT_DIM,
        );
        let mut tip = match &info.fallback_reason {
            Some(r) => format!("{}\n{r}", info.name),
            None => info.name.clone(),
        };
        if let Some(note) = audio_device::default_note(app) {
            tip = format!("{tip}\n{note}");
        }
        if let Some((_, measured)) = &latency {
            tip = format!("{tip}\n{measured}");
        }
        // Shown or not by the width of the load and xrun text: an id of its own keeps it from
        // shifting the ids of the widgets after it when it comes and goes.
        let resp = ui.interact(status_rect, ui.scope_id().with("audio-status"), Sense::click());
        resp.widget_info(|| widgets::button_info(ui, "Audio device settings"));
        if resp.on_hover_text(format!("{tip}\nClick for the audio device settings")).clicked() {
            audio_device::toggle(app);
        }
    }
    if search.left() >= group.right() + GAP - 0.5 {
        let resp = ui.interact(search, ui.scope_id().with("action-search"), Sense::click());
        painter.rect_filled(search, CornerRadius::same(255), if resp.hovered() { RAISED } else { PANEL });
        paint_icon(
            ui,
            Rect::from_center_size(search.left_center() + vec2(22.0, 0.0), vec2(16.0, 16.0)),
            Icon::Search,
            TEXT_DIM,
            16.0,
        );
        painter.text(
            search.left_center() + vec2(40.0, 0.0),
            Align2::LEFT_CENTER,
            "Search actions",
            theme::regular(13.0),
            TEXT_DIM,
        );
        let kbd = palette::shortcut_text(app, Action::ShowPalette);
        let kw = widgets::text_width(ui, &kbd, theme::mono(11.0)) + 16.0;
        label_pill(
            ui,
            Rect::from_min_size(search.right_center() - vec2(kw + 6.0, 12.0), vec2(kw, 24.0)),
            &kbd,
            RAISED,
            TEXT_DIM,
        );
        if resp.clicked() {
            app.palette = Some(Default::default());
        }
    }
}

/// Dragging the tempo pill changes the project tempo, like REAPER's tempo field.
fn tempo_drag(app: &mut ScytheApp, ui: &mut Ui, rect: Rect) {
    let resp = ui
        .interact(rect, ui.scope_id().with("tempo"), Sense::click_and_drag())
        .on_hover_text("Drag to change the tempo at the cursor, double-click to reset to 120, right-click for the timebase and play rate");
    resp.context_menu(|ui| timing_menu(app, ui));
    let at = app.position();
    let start_id = ui.scope_id().with("tempo-start");
    if resp.drag_started() {
        let bpm = app.project.tempo.bpm_at(at);
        ui.data_mut(|d| d.insert_temp(start_id, bpm));
    }
    if resp.dragged()
        && let (Some(origin), Some(now)) = (ui.input(|i| i.pointer.press_origin()), resp.interact_pointer_pos())
    {
        let start: f64 = ui.data(|d| d.get_temp(start_id)).unwrap_or(120.0);
        let bpm = (start + (origin.y - now.y) as f64 * 0.25).round().clamp(20.0, 400.0);
        app.gesture("Change tempo", |p| p.change_tempo(|t| t.set_bpm_at(at, bpm)));
    }
    if resp.drag_stopped() {
        app.end_gesture();
    }
    if resp.double_clicked() {
        app.edit("Change tempo", |p| p.change_tempo(|t| t.set_bpm_at(at, 120.0)));
    }
}

/// The project timebase and play rate.
fn timing_menu(app: &mut ScytheApp, ui: &mut Ui) {
    use scythe_core::timebase::{PlayRate, Timebase};
    ui.label("Timebase for items, envelopes and markers");
    let current = app.project.timebase;
    for tb in Timebase::ALL {
        if ui.radio(current == tb, tb.label()).clicked() {
            app.edit("Project timebase", |p| p.timebase = tb);
        }
    }
    let mut follow = app.project.tempo_follows_beats;
    if ui.checkbox(&mut follow, "Tempo markers keep their beat").changed() {
        app.edit("Tempo timebase", |p| p.tempo_follows_beats = follow);
    }
    ui.separator();
    let mut rate = app.project.playrate;
    ui.horizontal(|ui| {
        ui.label("Play rate");
        let field = egui::DragValue::new(&mut rate.rate).range(PlayRate::MIN..=PlayRate::MAX).speed(0.005).suffix("×");
        let r = ui.add(field);
        if r.changed() {
            app.gesture("Project play rate", |p| p.playrate.rate = rate.rate);
        }
        if r.drag_stopped() || r.lost_focus() {
            app.end_gesture();
        }
        if ui.button("1×").clicked() {
            app.edit("Project play rate", |p| p.playrate.rate = 1.0);
        }
    });
    if ui.checkbox(&mut rate.preserve_pitch, "Keep pitch at other play rates").changed() {
        app.edit("Project play rate", |p| p.playrate.preserve_pitch = rate.preserve_pitch);
    }
}

fn trim_float(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v:.2}") }
}

fn nav_rail(app: &mut ScytheApp, ui: &mut Ui, rect: Rect) {
    ui.painter().rect_filled(rect, CornerRadius::same(18), PANEL);
    let mut y = rect.top() + 8.0;
    let mut next = |h: f32| {
        let r = Rect::from_center_size(pos2(rect.center().x, y + h / 2.0), vec2(44.0, h));
        y += h + 4.0;
        r
    };
    let monitors = app.view.monitor_page;
    let setlist = app.view.setlist;
    let arrange = !monitors && !setlist;
    if rail_button(ui, next(44.0), Icon::Arrange, arrange, ACCENT, "Arrange").clicked() {
        app.view.monitor_page = false;
        app.view.setlist = false;
    }
    let tip = format!("Setlist ({})", palette::shortcut_text(app, Action::ToggleSetlist));
    if rail_button(ui, next(44.0), Icon::Setlist, setlist, ACCENT, &tip).clicked() {
        app.view.setlist = !setlist;
        app.view.monitor_page = false;
    }
    let docked_other = app.view.envelope_lanes || app.view.midi_editor.is_some();
    let mixer_shown = app.view.show_mixer && arrange && !docked_other;
    if rail_button(ui, next(44.0), Icon::Mixer, mixer_shown, ACCENT, "Mixer (Ctrl+M)").clicked() {
        app.view.show_mixer = !mixer_shown;
        if app.view.show_mixer {
            app.view.envelope_lanes = false;
            app.view.midi_editor = None;
        }
        app.view.monitor_page = false;
        app.view.setlist = false;
    }
    let lanes_shown = app.view.envelope_lanes && arrange;
    if rail_button(ui, next(44.0), Icon::Envelope, lanes_shown, ACCENT, "Envelope lanes").clicked() {
        app.view.envelope_lanes = !lanes_shown;
        app.view.monitor_page = false;
        app.view.setlist = false;
    }
    if rail_button(ui, next(44.0), Icon::Headphones, monitors, ACCENT, "Monitor mixes (in-ear)").clicked() {
        app.view.monitor_page = !monitors;
        app.view.setlist = false;
    }
    if rail_button(ui, next(44.0), Icon::Folder, false, ACCENT, "Insert media files (Insert)").clicked() {
        app.import_dialog();
    }
    if rail_button(ui, next(44.0), Icon::Fx, false, ACCENT, "FX browser").clicked() {
        app.view.inspector_tab = crate::app::InspectorTab::Fx;
        app.view.plugin_browser = true;
        app.view.monitor_page = false;
        app.view.setlist = false;
    }
    if rail_button(ui, next(44.0), Icon::Routing, false, ACCENT, "Routing").clicked() {
        app.view.inspector_tab = crate::app::InspectorTab::Sends;
    }
    let sep = next(1.0);
    ui.painter().rect_filled(Rect::from_center_size(sep.center(), vec2(24.0, 1.0)), CornerRadius::ZERO, RAISED_HI);
    let settings = app.view.surfaces.is_some();
    if rail_button(ui, next(44.0), Icon::Settings, settings, ACCENT, "Settings: audio and control surfaces").clicked() {
        app.view.surfaces = if settings { None } else { Some(surfaces::SurfacesWindow::open()) };
    }
}

/// What the last script printed, in a window until closed.
fn script_console(app: &mut ScytheApp, ui: &mut Ui) {
    let Some(text) = app.script_console.clone() else { return };
    let mut open = true;
    window::scythe_window("script-console", "ReaScript console", window::WindowKind::Panel).default_width(480.0).show(
        ui.ctx(),
        &mut open,
        |ui| {
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                ui.add(egui::Label::new(egui::RichText::new(text).font(theme::mono(12.0))).wrap());
            });
        },
    );
    if !open {
        app.script_console = None;
    }
}

fn toast(app: &mut ScytheApp, ui: &mut Ui, screen: Rect) {
    if crate::file_dialog::missed() {
        app.notify(scythe_chooser::NO_DIALOG);
    }
    let Some(msg) = app.toast().map(str::to_owned) else { return };
    let w = widgets::text_width(ui, &msg, theme::regular(13.0)) + 32.0;
    let r = Rect::from_center_size(
        pos2(screen.center().x, screen.bottom() - 36.0),
        vec2(w.min(screen.width() - 32.0), 36.0),
    );
    ui.painter().rect_filled(r, CornerRadius::same(255), RAISED_HI);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, msg, theme::regular(13.0), TEXT);
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
}

/// The metronome's settings, as in REAPER's metronome and pre-roll dialog: on or off, count-in,
/// pre-roll, level, and the device output it plays to (a drummer's in-ears instead of the PA).
/// Pre-roll, count-in at the bar line and the default output are preferences, as in REAPER.
fn metronome_menu(app: &mut ScytheApp, ui: &mut Ui) {
    use scythe_core::metronome::Metronome;
    use scythe_core::metronome::{
        COUNT_IN_AT_MEASURE, COUNT_IN_PLAY, COUNT_IN_RECORD, PREROLL_MID_MEASURE, PREROLL_PLAY, PREROLL_RECORD,
    };
    use scythe_core::units::{db_to_gain, gain_to_db};
    let m = app.project.metronome.clone();
    let mut on = m.enabled();
    if ui.checkbox(&mut on, "Metronome").changed() {
        app.set_metronome(on);
    }
    let mut play = m.has(COUNT_IN_PLAY);
    if ui.checkbox(&mut play, "Count-in before playback").changed() {
        app.change_metronome(|m| m.set(COUNT_IN_PLAY, play));
    }
    let mut record = m.has(COUNT_IN_RECORD);
    if ui.checkbox(&mut record, "Count-in before recording").changed() {
        app.change_metronome(|m| m.set(COUNT_IN_RECORD, record));
    }
    ui.horizontal(|ui| {
        ui.label("Count-in length");
        let mut measures = m.count_in_measures;
        let field = egui::DragValue::new(&mut measures).range(0.25..=16.0).speed(0.05).suffix(" bars");
        if ui.add(field).changed() {
            app.change_metronome(|m| m.count_in_measures = measures);
        }
    });
    let prefs = app.prefs.clone();
    let mut at_bar = prefs.preroll & COUNT_IN_AT_MEASURE != 0;
    if ui.checkbox(&mut at_bar, "Start count-in at start of measure").changed() {
        app.change_preferences(|p| p.preroll ^= COUNT_IN_AT_MEASURE);
    }
    ui.separator();
    for (bit, label) in [(PREROLL_PLAY, "Pre-roll before playback"), (PREROLL_RECORD, "Pre-roll before recording")] {
        let mut on = prefs.preroll & bit != 0;
        if ui.checkbox(&mut on, label).changed() {
            app.change_preferences(|p| p.preroll ^= bit);
        }
    }
    let mut preroll_at_bar = prefs.preroll & PREROLL_MID_MEASURE == 0;
    if ui.checkbox(&mut preroll_at_bar, "Start pre-roll at start of measure").changed() {
        app.change_preferences(|p| p.preroll ^= PREROLL_MID_MEASURE);
    }
    ui.horizontal(|ui| {
        ui.label("Pre-roll length");
        let mut measures = prefs.preroll_measures;
        let field = egui::DragValue::new(&mut measures).range(0.25..=16.0).speed(0.05).suffix(" bars");
        if ui.add(field).changed() {
            app.change_preferences(|p| p.preroll_measures = measures);
        }
    });
    ui.separator();
    ui.horizontal(|ui| {
        ui.label("Level");
        let mut db = gain_to_db(m.volume).max(-60.0);
        if ui.add(egui::Slider::new(&mut db, -60.0..=12.0).suffix(" dB")).changed() {
            app.change_metronome(|m| m.volume = if db <= -60.0 { 0.0 } else { db_to_gain(db) });
        }
    });
    ui.separator();
    let current = m.device_outputs().first().copied();
    let default = Metronome::default().outputs_or(prefs.metronome_default_output).first().copied();
    let outs = channels::Channels::outputs(app);
    let default_name = default.map_or("the master".to_owned(), |p| outs.label(p));
    if ui.radio(current.is_none(), format!("Default output ({default_name})")).clicked() {
        app.change_metronome(|m| m.outputs.clear());
        ui.close();
    }
    let encode = |(first, mono): channels::Pick| first as i64 | if mono { scythe_core::HwOut::MONO } else { 0 };
    let mut chosen = None;
    ui.menu_button("Play to device output", |ui| chosen = outs.output_menu(ui, current));
    if let Some(p) = chosen {
        app.change_metronome(|m| m.outputs = vec![encode(p)]);
        ui.close();
    }
    let mut chosen = None;
    let mut master = false;
    ui.menu_button("Default output (all projects)", |ui| {
        master = ui.radio(default.is_none(), "The master").clicked();
        chosen = outs.output_menu(ui, default);
    });
    if master || chosen.is_some() {
        let value = chosen.map_or(-1, encode);
        app.change_preferences(|p| p.metronome_default_output = value);
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_dialog::{Ask, Fake, fake};

    #[test]
    fn a_file_dialog_that_cannot_open_is_told() {
        let mut app = ScytheApp::with_devices(egui::Context::default(), &Default::default(), true);
        fake(Some(Fake::NoDialog));
        assert_eq!(rfd::FileDialog::new().ask_file(), None);
        fake(None);
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let screen = ui.max_rect();
            toast(&mut app, ui, screen);
        });
        out.textures_delta.clear();
        assert_eq!(app.toast(), Some(scythe_chooser::NO_DIALOG));
    }

    /// Frame time percentiles of the arrange view, mixer and MIDI editor on the project
    /// `SCYTHE_PROFILE_PROJECT` names, idle, playing, scrolling and zooming:
    /// `cargo test --release -p scythe-app ui_frame_profile -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn ui_frame_profile() {
        let Some(path) = std::env::var_os("SCYTHE_PROFILE_PROJECT") else { return };
        let frames: usize = std::env::var("SCYTHE_PROFILE_FRAMES").ok().and_then(|f| f.parse().ok()).unwrap_or(300);
        let only = std::env::var("SCYTHE_PROFILE_ONLY").unwrap_or_default();
        let ctx = egui::Context::default();
        let mut app = ScytheApp::with_devices(ctx.clone(), &Default::default(), true);
        app.open_path(std::path::Path::new(&path));
        let t = std::time::Instant::now();
        while app.media_loading() && t.elapsed() < std::time::Duration::from_secs(300) {
            app.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Comparing builds wants frames that do not move: silent meters, no playhead.
        let dump = std::env::var_os("SCYTHE_PROFILE_DUMP").is_some();
        if dump {
            app.edit("Mute", |p| {
                p.tracks.iter_mut().for_each(|t| t.muted = true);
                p.master.muted = true;
            });
        }
        let midi_item = app.project.tracks.iter().flat_map(|t| t.items.iter()).find(|it| {
            it.take().is_some_and(
                |t| matches!(&t.source, scythe_core::Source::Raw(c) if c.args().first().is_some_and(|k| k == "MIDI")),
            )
        });
        let midi_item = midi_item.map(|it| it.id);
        let scenario = |name: &str, app: &mut ScytheApp, step: &dyn Fn(&mut ScytheApp, usize)| {
            if (!only.is_empty() && !only.split(',').any(|o| name.starts_with(o)))
                || (dump && name.ends_with("playing"))
            {
                return;
            }
            let input = || egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 1000.0))),
                ..Default::default()
            };
            let mut times = Vec::with_capacity(frames);
            for k in 0..frames + 30 {
                step(app, k);
                let t = std::time::Instant::now();
                app.poll();
                app.idle_audio(true);
                let out = ctx.run_ui(input(), |ui| frame(app, ui));
                let texts: Vec<String> = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => Some(format!("{:?} {}", t.pos, t.galley.text())),
                        _ => None,
                    })
                    .collect();
                let prims = std::hint::black_box(ctx.tessellate(out.shapes, out.pixels_per_point));
                if k >= 30 {
                    times.push(t.elapsed().as_secs_f64() * 1000.0);
                }
                // The last frame's geometry, without texture coordinates (which follow the order
                // glyphs reached the font atlas), to compare builds.
                if k == frames + 29
                    && let Some(dir) = std::env::var_os("SCYTHE_PROFILE_DUMP")
                {
                    use std::fmt::Write;
                    let mut s = texts.join("\n");
                    for p in &prims {
                        let _ = writeln!(s, "clip {:?}", p.clip_rect);
                        if let egui::epaint::Primitive::Mesh(m) = &p.primitive {
                            for v in &m.vertices {
                                let _ = writeln!(s, "{:?} {:?}", v.pos, v.color);
                            }
                            let _ = writeln!(s, "{:?}", m.indices);
                        }
                    }
                    let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{name}.txt")), s);
                }
            }
            times.sort_by(f64::total_cmp);
            let p = |q: f64| times[((times.len() - 1) as f64 * q).round() as usize];
            println!("PROFILE {name:<22} p50 {:8.3} ms  p99 {:8.3} ms  max {:8.3} ms", p(0.5), p(0.99), p(1.0));
        };
        let none = |_: &mut ScytheApp, _: usize| {};
        let toggle = |app: &mut ScytheApp| {
            if !dump {
                app.toggle_play();
            }
        };
        scenario("arrange_idle", &mut app, &none);
        let (start, pps) = (app.view.start, app.view.px_per_sec);
        let scroll = |app: &mut ScytheApp, k: usize| {
            let swing = (k % 120) as f64;
            let back = if swing < 60.0 { swing } else { 120.0 - swing };
            app.view.start = start + back * 8.0 / pps;
            app.view.track_scroll = (back * 6.0) as f32;
        };
        let zoom = |app: &mut ScytheApp, k: usize| {
            let swing = (k % 80) as i32;
            let steps = if swing < 40 { swing } else { 80 - swing };
            app.view.px_per_sec = pps * 1.06f64.powi(steps);
        };
        let reset = |app: &mut ScytheApp| {
            app.view.start = start;
            app.view.track_scroll = 0.0;
            app.view.px_per_sec = pps;
        };
        scenario("arrange_scroll", &mut app, &scroll);
        reset(&mut app);
        scenario("arrange_zoom", &mut app, &zoom);
        reset(&mut app);
        toggle(&mut app);
        scenario("arrange_playing", &mut app, &none);
        toggle(&mut app);
        app.view.show_mixer = true;
        scenario("mixer_idle", &mut app, &none);
        toggle(&mut app);
        scenario("mixer_playing", &mut app, &none);
        toggle(&mut app);
        app.view.show_mixer = false;
        if let Some(id) = midi_item {
            app.view.midi_editor = Some(id);
            scenario("midi_editor_idle", &mut app, &none);
            toggle(&mut app);
            scenario("midi_editor_playing", &mut app, &none);
            toggle(&mut app);
            app.view.midi_editor = None;
        }
    }

    /// Times whole window frames (session poll, `frame`, tessellation) on the project
    /// `SCYTHE_BENCH_PROJECT` names, for `scripts/bench.sh`:
    /// `cargo test --release -p scythe-app ui_frame_bench -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn ui_frame_bench() {
        let Some(path) = std::env::var_os("SCYTHE_BENCH_PROJECT") else { return };
        let run = |app: &mut ScytheApp, ctx: &egui::Context, frames: usize| {
            let input = || egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 1000.0))),
                ..Default::default()
            };
            let mut times = Vec::with_capacity(frames);
            for _ in 0..frames {
                let t = std::time::Instant::now();
                app.poll();
                app.idle_audio(true);
                let out = ctx.run_ui(input(), |ui| frame(app, ui));
                std::hint::black_box(ctx.tessellate(out.shapes, out.pixels_per_point));
                times.push(t.elapsed().as_secs_f64() * 1000.0);
            }
            times.sort_by(f64::total_cmp);
            times[frames / 2]
        };
        let settle = |app: &mut ScytheApp| {
            let t = std::time::Instant::now();
            while app.media_loading() && t.elapsed() < std::time::Duration::from_secs(120) {
                app.poll();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        let ctx = egui::Context::default();
        let mut app = ScytheApp::with_devices(ctx.clone(), &Default::default(), true);
        app.open_path(std::path::Path::new(&path));
        settle(&mut app);
        run(&mut app, &ctx, 30);
        println!("METRIC ui.frame_idle {:.4} ms", run(&mut app, &ctx, 200));
        app.toggle_play();
        run(&mut app, &ctx, 10);
        println!("METRIC ui.frame_playing {:.4} ms", run(&mut app, &ctx, 200));
        app.toggle_play();

        if let Some(midi) = std::env::var_os("SCYTHE_BENCH_MIDI_PROJECT") {
            let ctx = egui::Context::default();
            let mut app = ScytheApp::with_devices(ctx.clone(), &Default::default(), true);
            app.open_path(std::path::Path::new(&midi));
            settle(&mut app);
            run(&mut app, &ctx, 30);
            println!("METRIC ui.frame_midi {:.4} ms", run(&mut app, &ctx, 200));
        }

        let request = scythe_engine::DeviceRequest { no_input: true, ..Default::default() };
        // The window coming up on a driver that takes half a second per host, and until the
        // device plays.
        let ctx = egui::Context::default();
        scythe_engine::devices::simulate_slow_driver(std::time::Duration::from_millis(500));
        let t = std::time::Instant::now();
        let mut app = ScytheApp::with_devices(ctx.clone(), &request, false);
        println!("METRIC ui.startup_slow_driver {:.4} ms", t.elapsed().as_secs_f64() * 1000.0);
        while app.engine.health().silent && t.elapsed().as_secs() < 30 {
            run(&mut app, &ctx, 1);
        }
        println!("METRIC ui.startup_slow_driver_to_playing {:.4} ms", t.elapsed().as_secs_f64() * 1000.0);
        scythe_engine::devices::simulate_slow_driver(std::time::Duration::ZERO);
        app.open_path(std::path::Path::new(&path));
        settle(&mut app);
        run(&mut app, &ctx, 10);
        println!("METRIC ui.frame_idle_device {:.4} ms", run(&mut app, &ctx, 100));
        app.view.audio_device = Some(audio_device::AudioDeviceWindow::open(&app));
        run(&mut app, &ctx, 10);
        println!("METRIC ui.frame_device_window {:.4} ms", run(&mut app, &ctx, 100));
        let t = std::time::Instant::now();
        app.view.audio_device = Some(audio_device::AudioDeviceWindow::open(&app));
        println!("METRIC ui.device_window_open {:.4} ms", t.elapsed().as_secs_f64() * 1000.0);

        // A driver that takes half a second for each host it is asked about, as ASIO and WASAPI
        // drivers can: the window opening and the frames while it is asked.
        scythe_engine::devices::simulate_slow_driver(std::time::Duration::from_millis(500));
        let t = std::time::Instant::now();
        app.view.audio_device = Some(audio_device::AudioDeviceWindow::open(&app));
        println!("METRIC ui.device_window_open_slow_driver {:.4} ms", t.elapsed().as_secs_f64() * 1000.0);
        println!("METRIC ui.frame_device_window_slow_driver {:.4} ms", run(&mut app, &ctx, 30));

        // Apply on the device page, through the same slow driver: how long the click holds
        // the window, the frames while the devices open, and until they play.
        let mut state = app.view.audio_device.take().expect("the window is open");
        let t = std::time::Instant::now();
        audio_device::apply(&mut app, &mut state);
        println!("METRIC ui.apply_slow_driver {:.4} ms", t.elapsed().as_secs_f64() * 1000.0);
        app.view.audio_device = Some(state);
        println!("METRIC ui.frame_applying_slow_driver {:.4} ms", run(&mut app, &ctx, 10));
        while (app.engine.health().silent || app.waiting_for_device()) && t.elapsed().as_secs() < 30 {
            run(&mut app, &ctx, 1);
        }
        println!("METRIC ui.apply_slow_driver_to_playing {:.4} ms", t.elapsed().as_secs_f64() * 1000.0);
        scythe_engine::devices::simulate_slow_driver(std::time::Duration::ZERO);
    }
}
