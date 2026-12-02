use egui::{Align2, CornerRadius, Id, Rect, Sense, Ui, pos2, vec2};
use scythe_core::fx_chain::Parallel;
use scythe_core::midi_route::{MidiDevice, MidiInput, SendMidi};
use scythe_core::timebase::Timebase;
use scythe_core::units::format_db;
use scythe_core::{ChannelMode, EnvelopeKind, FxSlot, HwOut, Send, SendMode, TrackId};
use scythe_engine::fx::{FxOwner, FxStatus};

use crate::app::{FxTarget, InspectorTab, PresetSource, ScytheApp};
use crate::theme::{self, ACCENT, BG, PANEL, RAISED, RAISED_HI, TEXT, TEXT_DIM, TEXT_MID, track_color, with_alpha};
use crate::ui::widgets::{self, Icon, switch, text_pill};

const ROW_H: f32 = 50.0;

fn settings_of(app: &mut ScytheApp, id: TrackId) -> scythe_core::Track {
    app.track_settings(id).expect("the inspected track exists")
}

fn track_card(app: &mut ScytheApp, ui: &mut Ui, rect: Rect) {
    let painter = ui.painter().clone();
    let Some(track_id) = app.sel.track.filter(|t| app.project.track(*t).is_some()) else {
        let r = Rect::from_min_size(rect.min, vec2(rect.width(), 120.0));
        painter.rect_filled(r, CornerRadius::same(18), PANEL);
        painter.text(r.center(), Align2::CENTER_CENTER, "Select a track to inspect it", theme::regular(13.0), TEXT_DIM);
        return;
    };
    let track = settings_of(app, track_id);
    let index = app.project.track_index(track_id).unwrap();
    let color = track_color(track.color);

    // The card fits what the tabs lay out, so its background is filled in once they are done.
    let background = painter.add(egui::Shape::Noop);
    let inner = rect.shrink(16.0);
    let clip = painter.with_clip_rect(rect);

    // Identity.
    let badge = Rect::from_min_size(inner.min, vec2(44.0, 44.0));
    clip.rect_filled(badge, CornerRadius::same(12), with_alpha(color, 0x2e));
    clip.circle_filled(badge.center(), 7.0, color);
    let mut name = track.name.clone();
    let name_rect =
        Rect::from_min_size(pos2(badge.right() + 12.0, badge.top() + 2.0), vec2(inner.width() - 56.0 - 76.0, 24.0));
    // Record input: a menu of the device's inputs, mono and in pairs, and the MIDI inputs, as
    // REAPER's; right-click picks the MIDI channel.
    let midi_input = MidiInput::from_rec_input(track.rec_input);
    let keep_channel =
        |device: MidiDevice| MidiInput { device, channel: midi_input.and_then(|i| i.channel) }.rec_input();
    let mut midi_inputs: Vec<(i64, String)> = vec![
        (keep_channel(MidiDevice::All), "All MIDI inputs".to_owned()),
        (keep_channel(MidiDevice::VirtualKeyboard), "Virtual MIDI keyboard".to_owned()),
    ];
    midi_inputs.extend(
        app.midi_devices.inputs.iter().filter(|p| p.present).map(|p| {
            (keep_channel(MidiDevice::Port(p.number)), app.midi_devices.input_label(MidiDevice::Port(p.number)))
        }),
    );
    let audio_ins = crate::ui::channels::Channels::inputs(app);
    let audio_pick = (track.rec_input >= 0 && midi_input.is_none() && track.rec_input & (512 | 2048 | 4096) == 0)
        .then_some(((track.rec_input & 511) as usize, track.rec_input & 1024 == 0));
    let input_label = match (track.rec_input, midi_input) {
        (v, _) if v < 0 => "No input".to_owned(),
        (_, Some(i)) => {
            let device = match i.device {
                MidiDevice::All => "MIDI".to_owned(),
                MidiDevice::VirtualKeyboard => "VKB".to_owned(),
                MidiDevice::Port(n) => format!("MIDI·{}", n + 1),
            };
            i.channel.map_or(device.clone(), |c| format!("{device} {}", c + 1))
        }
        (v, None) => audio_ins.short(((v & 511) as usize, v & 1024 == 0)),
    };
    let input_hover = match midi_input {
        Some(i) => format!(
            "{}, {} (click to change the input, right-click for the next MIDI channel)",
            app.midi_devices.input_label(i.device),
            i.channel.map_or("all channels".to_owned(), |c| format!("channel {}", c + 1))
        ),
        None => format!(
            "{} (click to change). MIDI plays the track's instrument while armed with monitoring on",
            audio_pick.map_or("No input".to_owned(), |p| audio_ins.label(p))
        ),
    };
    let input_pill = Rect::from_min_size(pos2(inner.right() - 70.0, badge.top() + 2.0), vec2(70.0, 24.0));
    let mon_pill = Rect::from_min_size(pos2(inner.right() - 70.0, badge.top() + 28.0), vec2(70.0, 18.0));
    let mon_fg = if track.monitor { if track.armed { theme::PINK } else { TEXT } } else { TEXT_DIM };
    let auto_pill = Rect::from_min_size(pos2(inner.right() - 150.0, badge.top() + 28.0), vec2(74.0, 18.0));
    let mode = track.auto_mode;
    let auto_fg = if mode.writes() { theme::PINK } else { TEXT_DIM };
    if text_pill(ui, auto_pill, mode.label(), theme::mono(10.0), BG, auto_fg)
        .on_hover_text(
            "Automation mode (click to change). Touch, Latch and Write record fader and pan moves while playing.",
        )
        .clicked()
    {
        let next = scythe_core::AutoMode::ALL[(mode.rpp_code() as usize + 1) % scythe_core::AutoMode::ALL.len()];
        app.edit("Automation mode", |p| p.track_mut(track_id).unwrap().auto_mode = next);
    }
    use scythe_core::recording::MonitorMode;
    let monitor = track.monitor_mode();
    let mon_label = match monitor {
        MonitorMode::Off => "Mon off",
        MonitorMode::On => "Mon on",
        MonitorMode::Auto => "Mon auto",
    };
    let mon = text_pill(ui, mon_pill, mon_label, theme::mono(10.0), BG, mon_fg).on_hover_text(format!(
        "Input monitoring while armed: off, on or auto (tape style, not during playback). Records: {}. \
         Right-click for the record mode, monitoring and lanes.",
        track.rec_mode.label()
    ));
    if mon.clicked() {
        let next = MonitorMode::ALL[(MonitorMode::ALL.iter().position(|m| *m == monitor).unwrap_or(0) + 1) % 3];
        let peers = app.selection_peers(track_id);
        app.edit("Set input monitoring", |p| {
            p.track_mut(track_id).unwrap().set_monitor_mode(next);
            for &k in &peers {
                p.tracks[k].set_monitor_mode(next);
            }
        });
    }
    mon.context_menu(|ui| crate::ui::recording::track_menu(app, ui, track_id));
    let input_label = widgets::truncate(ui, &input_label, &theme::mono(11.0), input_pill.width() - 10.0);
    let resp = text_pill(
        ui,
        input_pill,
        &input_label,
        theme::mono(11.0),
        BG,
        if track.armed { theme::PINK } else { TEXT_DIM },
    )
    .on_hover_text(input_hover);
    let mut next_input = None;
    egui::Popup::menu(&resp).show(|ui| {
        if let Some((first, mono)) = audio_ins.input_menu(ui, audio_pick) {
            next_input = Some(first as i64 | if mono { 0 } else { 1024 });
        }
        ui.menu_button("Input: MIDI", |ui| {
            for (value, label) in &midi_inputs {
                if ui.selectable_label(track.rec_input == *value, label).clicked() {
                    next_input = Some(*value);
                }
            }
        });
        if ui.selectable_label(track.rec_input < 0, "Input: None").clicked() {
            next_input = Some(-1);
        }
    });
    if let Some(next) = next_input {
        set_rec_input(app, track_id, next);
    }
    if resp.secondary_clicked()
        && let Some(i) = midi_input
    {
        let channel = match i.channel {
            None => Some(0),
            Some(15) => None,
            Some(c) => Some(c + 1),
        };
        let next = MidiInput { channel, ..i }.rec_input();
        set_rec_input(app, track_id, next);
    }
    let edit = egui::TextEdit::singleline(&mut name)
        .frame(egui::Frame::NONE)
        .font(theme::semibold(17.0))
        .hint_text("Track name");
    let resp = ui.put(name_rect, edit);
    if resp.changed() {
        app.gesture("Rename track", |p| p.track_mut(track_id).unwrap().name = name.clone());
    }
    if resp.lost_focus() {
        app.end_gesture();
    }
    let parent = app.project.folder_parents()[index].map(|p| app.project.tracks[p].name.clone());
    let sub = match parent {
        Some(p) => format!("Track {} · in folder {p}", index + 1),
        None => format!("Track {} · {} items", index + 1, app.project.tracks[index].items.len()),
    };
    let room = auto_pill.left() - badge.right() - 20.0;
    let sub =
        if widgets::text_width(ui, &sub, theme::regular(12.0)) <= room { sub } else { format!("Track {}", index + 1) };
    let sub = widgets::truncate(ui, &sub, &theme::regular(12.0), room);
    clip.text(
        pos2(badge.right() + 12.0, badge.bottom() - 9.0),
        Align2::LEFT_CENTER,
        sub,
        theme::regular(12.0),
        TEXT_DIM,
    );

    // Tabs.
    let tabs = Rect::from_min_size(pos2(inner.left(), badge.bottom() + 16.0), vec2(inner.width(), 40.0));
    clip.rect_filled(tabs, CornerRadius::same(255), BG);
    let tw = (tabs.width() - 8.0 - 8.0) / 3.0;
    for (k, (tab, label)) in
        [(InspectorTab::Fx, "FX"), (InspectorTab::Sends, "Sends"), (InspectorTab::Envelopes, "Envelopes")]
            .into_iter()
            .enumerate()
    {
        let r = Rect::from_min_size(pos2(tabs.left() + 4.0 + k as f32 * (tw + 4.0), tabs.top() + 4.0), vec2(tw, 32.0));
        let active = app.view.inspector_tab == tab;
        let (bg, fg) = if active { (RAISED_HI, TEXT) } else { (egui::Color32::TRANSPARENT, TEXT_DIM) };
        if text_pill(ui, r, label, theme::semibold(12.0), bg, fg).clicked() {
            app.view.inspector_tab = tab;
        }
    }

    // The tab's content scrolls under the tabs when it is taller than the card.
    let area = Rect::from_min_max(pos2(rect.left(), tabs.bottom() + 8.0), rect.max);
    let scroll_id = Id::unique("inspector-scroll");
    let mut scroll: f32 = ui.data(|d| d.get_temp(scroll_id)).unwrap_or(0.0);
    if ui.rect_contains_pointer(area) {
        scroll -= ui.input(|i| i.smooth_scroll_delta.y);
    }
    let mut content = ui.new_child(egui::UiBuilder::new().max_rect(area));
    content.set_clip_rect(area.intersect(ui.clip_rect()));
    let ui = &mut content;
    let clip = painter.with_clip_rect(area);
    let start = tabs.bottom() + 16.0;
    let mut y = start - scroll;
    match app.view.inspector_tab {
        InspectorTab::Fx => fx_tab(app, ui, &clip, inner, &mut y, track_id),
        InspectorTab::Sends => sends_tab(app, ui, &clip, inner, &mut y, track_id),
        InspectorTab::Envelopes => envelopes_tab(app, ui, &clip, inner, &mut y, track_id),
    }
    if app.view.inspector_tab != InspectorTab::Sends && !track.sends.is_empty() {
        y += 8.0;
        clip.text(pos2(inner.left(), y + 8.0), Align2::LEFT_CENTER, "Sends", theme::semibold(12.0), TEXT_DIM);
        y += 22.0;
        for s in &track.sends {
            let r = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 40.0));
            clip.rect_filled(r, CornerRadius::same(12), RAISED);
            let dest = app.project.track(s.dest).map_or("?".to_owned(), |t| t.name.clone());
            let dest = widgets::truncate(ui, &dest, &theme::regular(13.0), r.width() - 100.0);
            clip.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, dest, theme::regular(13.0), TEXT);
            clip.text(
                r.right_center() - vec2(12.0, 0.0),
                Align2::RIGHT_CENTER,
                format!("{} dB", format_db(s.volume)),
                theme::mono(12.0),
                TEXT_DIM,
            );
            y += 46.0;
        }
    }
    let overflow = (y + scroll + 10.0 - rect.bottom()).max(0.0);
    let clamped = scroll.clamp(0.0, overflow);
    if clamped != scroll {
        ui.ctx().request_repaint();
    }
    ui.data_mut(|d| d.insert_temp(scroll_id, clamped));
    let bottom = if overflow > 0.0 { rect.bottom() } else { (y + 10.0).min(rect.bottom()) };
    let panel = Rect::from_min_max(rect.min, pos2(rect.right(), bottom));
    painter.set(background, egui::epaint::RectShape::filled(panel, CornerRadius::same(18), PANEL));
}

/// A plugin binary the browser can add.
enum Installed {
    Clap(scythe_engine::clap_host::ClapDescriptor),
    Lv2(scythe_engine::lv2::Lv2Info),
    Vst3(scythe_engine::vst3_host::Vst3Info),
}

impl Installed {
    fn label(&self) -> String {
        match self {
            Self::Clap(d) => format!("{} · {}", d.name, d.vendor),
            Self::Lv2(i) => i.name.clone(),
            Self::Vst3(i) => format!("{} · {}", i.name, i.vendor),
        }
    }

    fn format(&self) -> &'static str {
        match self {
            Self::Clap(_) => "CLAP",
            Self::Lv2(_) => "LV2",
            Self::Vst3(_) => "VST3",
        }
    }

    fn slot(&self) -> scythe_core::FxSlot {
        match self {
            Self::Clap(d) => scythe_engine::fx::clap_slot(d),
            Self::Lv2(i) => scythe_engine::fx::lv2_slot(i),
            Self::Vst3(i) => scythe_engine::fx::vst3_slot(i),
        }
    }
}

/// The installed plugins known so far, and how far the background scan has got while it runs.
fn installed_plugins(app: &ScytheApp) -> (Vec<Installed>, Option<scythe_engine::plugin_scan::Progress>) {
    let installed = app.engine.fx().catalog().snapshot();
    let mut out: Vec<Installed> = installed.clap.iter().cloned().map(Installed::Clap).collect();
    out.extend(installed.lv2.iter().cloned().map(Installed::Lv2));
    out.extend(installed.vst3.iter().cloned().map(Installed::Vst3));
    (out, installed.scanning.then_some(installed.progress))
}

fn fx_tab(app: &mut ScytheApp, ui: &mut Ui, painter: &egui::Painter, inner: Rect, y: &mut f32, track_id: TrackId) {
    let track = settings_of(app, track_id);
    let frozen = scythe_core::freeze::levels(&track);
    if frozen > 0 {
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 32.0));
        painter.rect_filled(r, CornerRadius::same(10), RAISED);
        let label = if frozen > 1 { format!("Frozen ({frozen} levels)") } else { "Frozen".to_owned() };
        painter.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, label, theme::semibold(12.0), TEXT);
        let pill = Rect::from_min_size(pos2(r.right() - 84.0, r.center().y - 11.0), vec2(76.0, 22.0));
        if text_pill(ui, pill, "Unfreeze", theme::regular(11.0), BG, TEXT_MID)
            .on_hover_text("Restore the effects and items of the last freeze")
            .clicked()
        {
            app.unfreeze_track(track_id);
        }
        *y += 38.0;
    }
    for (i, fx) in track.fx.iter().enumerate() {
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), ROW_H));
        painter.rect_filled(r, CornerRadius::same(12), RAISED);
        let num = Rect::from_center_size(r.left_center() + vec2(25.0, 0.0), vec2(26.0, 26.0));
        painter.rect_filled(num, CornerRadius::same(8), BG);
        painter.text(num.center(), Align2::CENTER_CENTER, (i + 1).to_string(), theme::mono(11.0), TEXT_DIM);
        let rig = scythe_engine::rig::is_rig(fx).then(|| scythe_engine::rig::read(fx)).flatten();
        // While a model or IR is previewed, its own name stands in for the cache file's.
        let rig = rig.map(|mut s| {
            if let Some(t) = app.nam_target(track_id, i) {
                if let Some(n) = crate::ui::rig::previewed(app, &t, false) {
                    s.amp.model = Some(format!("{n}.nam"));
                }
                if let Some(n) = crate::ui::rig::previewed(app, &t, true) {
                    s.cab.ir = Some(format!("{n}.wav"));
                }
            }
            s
        });
        let (short, kind) = split_plugin_name(&fx.name);
        let short = match &rig {
            Some(s) => match app.nam_target(track_id, i) {
                Some(t) => {
                    crate::ui::rig::shown_rig_name(app, &t, scythe_session::rig::RigAt { track: track_id, index: i }, s)
                }
                None => scythe_engine::rig::container_name(fx).unwrap_or_else(|| "Rig".into()),
            },
            None => short.to_string(),
        };
        let nam = scythe_engine::fx::nam_settings(fx);
        let fx_status = app.engine.fx().status(Some(track_id), fx, i).cloned();
        let hosted = matches!(fx_status, Some(FxStatus::Hosted(_))) || app.has_gfx(Some(track_id), i);
        let stock = crate::ui::fx_editor::kind(app, Some(track_id), fx, i).is_some();
        let text_w =
            if nam.is_some() || rig.is_some() || hosted || stock { r.width() - 162.0 } else { r.width() - 110.0 };
        let name = widgets::truncate(ui, &short, &theme::semibold(13.0), text_w);
        painter.text(
            pos2(num.right() + 12.0, r.center().y - 8.0),
            Align2::LEFT_CENTER,
            name,
            theme::semibold(13.0),
            if fx.enabled { TEXT } else { TEXT_DIM },
        );
        let nam_model = nam.as_ref().and_then(|s| s.model.as_ref()).map(|m| {
            let path = std::path::Path::new(m);
            app.nam.library.entry(path).map_or_else(
                || path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
                |e| e.name.clone(),
            )
        });
        let (head, rest) = match &fx_status {
            _ if rig.is_some() => ("guitar rig".to_owned(), rig_summary(rig.as_ref().unwrap())),
            _ if fx.is_container() => {
                let n = fx.container_children().len();
                ("container".to_owned(), format!("{n} FX"))
            }
            Some(FxStatus::Native(_)) if nam.is_some() => {
                ("NAM".to_owned(), nam_model.unwrap_or_else(|| "no model loaded".to_owned()))
            }
            Some(FxStatus::Native(what)) => (kind.to_string(), what.to_string()),
            Some(FxStatus::Hosted(_)) => (kind.to_string(), "hosted".to_owned()),
            Some(FxStatus::Unavailable(why)) => (kind.to_string(), format!("bypassed: {why}")),
            None => (kind.to_string(), "not loaded".to_owned()),
        };
        // The chain marks go first: the description after them is long and gets cut.
        let status = format!("{head}{} · {rest}", chain_marks(fx));
        let detail = widgets::truncate(ui, &status, &theme::regular(11.0), text_w);
        painter.text(
            pos2(num.right() + 12.0, r.center().y + 9.0),
            Align2::LEFT_CENTER,
            detail,
            theme::regular(11.0),
            TEXT_DIM,
        );
        let sw = Rect::from_min_size(pos2(r.right() - 12.0 - 36.0, r.center().y - 11.0), vec2(36.0, 22.0));
        let row = ui.interact(r, Id::unique(("fx-row", track_id, i)), Sense::click());
        row.widget_info(|| widgets::button_info(ui, &format!("FX {short}")));
        let row = match &rig {
            Some(s) => row.on_hover_text(format!("{short}\n{}\nClick or Edit to open the rig", rig_summary(s))),
            None => row,
        };
        if nam.is_some() || rig.is_some() {
            let open = app.nam.panel.is_some() && app.nam.panel == app.nam_target(track_id, i);
            let pill = Rect::from_min_size(pos2(sw.left() - 52.0, r.center().y - 11.0), vec2(44.0, 22.0));
            let (bg, fg) = if open { (ACCENT, BG) } else { (BG, TEXT_DIM) };
            if text_pill(ui, pill, "Edit", theme::regular(11.0), bg, fg)
                .on_hover_text(if rig.is_some() {
                    "The rig: gate, amp, cab, EQ and output, its snapshots, presets and browsers"
                } else {
                    "Models, levels, snapshots and the model browser"
                })
                .clicked()
            {
                app.toggle_nam_panel(track_id, i);
            }
        } else if hosted {
            let open = app.editor_open(Some(track_id), i);
            let pill = Rect::from_min_size(pos2(sw.left() - 52.0, r.center().y - 11.0), vec2(44.0, 22.0));
            let (bg, fg) = if open { (ACCENT, BG) } else { (BG, TEXT_DIM) };
            if text_pill(ui, pill, "Edit", theme::regular(11.0), bg, fg)
                .on_hover_text(if open { "Close the plugin's editor" } else { "Open the plugin's own editor or view" })
                .clicked()
            {
                app.toggle_editor(Some(track_id), i);
            }
        } else if stock {
            let open = crate::ui::fx_editor::is_open(app, Some(track_id), i);
            let pill = Rect::from_min_size(pos2(sw.left() - 52.0, r.center().y - 11.0), vec2(44.0, 22.0));
            let (bg, fg) = if open { (ACCENT, BG) } else { (BG, TEXT_DIM) };
            if text_pill(ui, pill, "Edit", theme::regular(11.0), bg, fg)
                .on_hover_text(if open { "Close the editor" } else { "Open the graphical editor" })
                .clicked()
            {
                crate::ui::fx_editor::toggle(app, Some(track_id), i);
            }
        }
        row.context_menu(|ui| {
            if nam.is_some()
                && ui.button("Make guitar rig").on_hover_text("Gate, amp, cab, EQ and output in one slot").clicked()
            {
                if let Some(t) = app.nam_target(track_id, i) {
                    app.nam_make_rig(&t);
                }
                ui.close();
            }
            if hosted && ui.button("Open editor").clicked() {
                app.toggle_editor(Some(track_id), i);
                ui.close();
            }
            if stock && ui.button("Open editor").clicked() {
                crate::ui::fx_editor::toggle(app, Some(track_id), i);
                ui.close();
            }
            ui.menu_button("Save preset", |ui| {
                let id = Id::unique(("fx-preset-name", track_id, i));
                let mut name =
                    ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_else(|| app.new_preset_name(track_id, i));
                let edit = ui.text_edit_singleline(&mut name);
                let entered = edit.lost_focus() && ui.input(|inp| inp.key_pressed(egui::Key::Enter));
                if ui.button("Save").clicked() || entered {
                    app.save_fx_preset(track_id, i, &name);
                    ui.data_mut(|d| d.remove::<String>(id));
                    ui.close();
                } else {
                    ui.data_mut(|d| d.insert_temp(id, name));
                }
            });
            let presets = app.fx_presets(track_id, i);
            ui.add_enabled_ui(!presets.is_empty(), |ui| {
                ui.menu_button("Load preset", |ui| {
                    for (name, source) in &presets {
                        if ui.button(name).clicked() {
                            app.load_fx_preset(track_id, i, source);
                            ui.close();
                        }
                    }
                });
            });
            let own: Vec<_> = presets
                .iter()
                .filter(|(_, s)| matches!(s, PresetSource::Reaper(..) | PresetSource::FxChain(_)))
                .collect();
            ui.add_enabled_ui(!own.is_empty(), |ui| {
                ui.menu_button("Rename or delete preset", |ui| {
                    for (n, (name, source)) in own.iter().enumerate() {
                        ui.menu_button(name.as_str(), |ui| {
                            let id = Id::unique(("fx-preset-rename", track_id, i, n));
                            let mut to = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_else(|| name.clone());
                            let edit = ui.text_edit_singleline(&mut to);
                            let entered = edit.lost_focus() && ui.input(|inp| inp.key_pressed(egui::Key::Enter));
                            if ui.button("Rename").clicked() || entered {
                                app.rename_fx_preset(source, &to);
                                ui.data_mut(|d| d.remove::<String>(id));
                                ui.close();
                            } else {
                                ui.data_mut(|d| d.insert_temp(id, to));
                            }
                            if ui.button("Delete").clicked() {
                                app.delete_fx_preset(source);
                                ui.close();
                            }
                        });
                    }
                });
            });
            if ui.button("Import preset library…").clicked() {
                app.import_fx_presets(track_id, i);
                ui.close();
            }
            if ui.button("Export preset library…").clicked() {
                app.export_fx_presets(track_id, i);
                ui.close();
            }
            ui.separator();
            slot_chain_menu(app, ui, track_id, i);
            if ui.button("Remove plugin").clicked() {
                app.edit("Remove plugin", |p| {
                    p.track_mut(track_id).unwrap().fx.remove(i);
                });
                ui.close();
            }
        });
        if switch(ui, sw, fx.enabled, ACCENT).on_hover_text("Bypass").clicked() {
            app.edit("Toggle FX bypass", |p| {
                let slot = &mut p.track_mut(track_id).unwrap().fx[i];
                slot.enabled = !slot.enabled;
            });
        }
        if row.clicked() {
            if rig.is_some() {
                app.toggle_nam_panel(track_id, i);
            } else {
                toggle_params(app, FxOwner::Track(track_id), vec![i]);
            }
        }
        *y += ROW_H + 6.0;
        if fx.is_container() && rig.is_none() {
            *y += container_rows(app, ui, painter, inner, *y, track_id, i);
        }
        *y += params_if_expanded(app, ui, painter, inner, *y, &FxOwner::Track(track_id), &[i]);
    }
    side_chain_rows(app, ui, painter, inner, y, track_id, FxTarget::Input);
    side_chain_rows(app, ui, painter, inner, y, track_id, FxTarget::Monitor);
    let add = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 40.0));
    let resp = ui.allocate_rect(add, Sense::click());
    resp.widget_info(|| widgets::button_info(ui, "Add plugin"));
    if resp.hovered() {
        painter.rect_filled(add, CornerRadius::same(12), RAISED);
    }
    widgets::paint_icon(
        ui,
        Rect::from_center_size(add.center() - vec2(40.0, 0.0), vec2(14.0, 14.0)),
        Icon::Plus,
        TEXT_DIM,
        14.0,
    );
    painter.text(add.center() + vec2(8.0, 0.0), Align2::CENTER_CENTER, "Add plugin", theme::semibold(12.0), TEXT_DIM);
    if resp.clicked() {
        app.view.plugin_browser = !app.view.plugin_browser;
    }
    *y += 46.0;
    if app.view.plugin_browser {
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 26.0));
        let third = r.width() / 3.0;
        for (k, (target, label)) in
            [(FxTarget::Track, "Track FX"), (FxTarget::Input, "Input FX"), (FxTarget::Monitor, "Monitoring FX")]
                .into_iter()
                .enumerate()
        {
            let pill = Rect::from_min_size(pos2(r.left() + k as f32 * third, r.top()), vec2(third - 4.0, 24.0));
            let on = app.view.fx_target == target;
            let (bg, fg) = if on { (ACCENT, BG) } else { (RAISED, TEXT_DIM) };
            let tip = match target {
                FxTarget::Track => "Add to the track's effects",
                FxTarget::Input => "Add to the record input chain, on the live input the track monitors",
                FxTarget::Monitor => {
                    "Add to the monitoring chain after the master: heard on the device, never rendered"
                }
            };
            if text_pill(ui, pill, label, theme::regular(11.0), bg, fg).on_hover_text(tip).clicked() {
                app.view.fx_target = target;
            }
        }
        *y += 32.0;
        let (plugins, scanning) = installed_plugins(app);
        if let Some(progress) = &scanning {
            let text = match progress.total {
                0 => "Scanning plugins…".to_owned(),
                total => format!("Scanning plugins… {} of {total}", progress.done),
            };
            let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 24.0));
            ui.allocate_rect(r, Sense::click())
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text.as_str()));
            painter.text(
                pos2(inner.left() + 4.0, *y + 12.0),
                Align2::LEFT_CENTER,
                text,
                theme::regular(11.0),
                TEXT_DIM,
            );
            *y += 28.0;
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 32.0));
        let resp = ui.allocate_rect(r, Sense::click());
        resp.widget_info(|| widgets::button_info(ui, "FX container"));
        painter.rect_filled(r, CornerRadius::same(10), if resp.hovered() { RAISED_HI } else { RAISED });
        painter.text(
            r.left_center() + vec2(12.0, 0.0),
            Align2::LEFT_CENTER,
            "FX container",
            theme::regular(12.0),
            TEXT,
        );
        painter.text(
            r.right_center() - vec2(12.0, 0.0),
            Align2::RIGHT_CENTER,
            "routing",
            theme::regular(11.0),
            TEXT_DIM,
        );
        if resp.on_hover_text("A chain of its own, with its own channels and pin routing").clicked() {
            add_to_target(app, track_id, FxSlot::container());
            app.view.plugin_browser = false;
        }
        *y += 36.0;
        if app.view.fx_target == FxTarget::Track {
            let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 32.0));
            let resp = ui.allocate_rect(r, Sense::click());
            resp.widget_info(|| widgets::button_info(ui, "Guitar rig"));
            painter.rect_filled(r, CornerRadius::same(10), if resp.hovered() { RAISED_HI } else { RAISED });
            painter.text(
                r.left_center() + vec2(12.0, 0.0),
                Align2::LEFT_CENTER,
                "Guitar rig",
                theme::regular(12.0),
                TEXT,
            );
            painter.text(
                r.right_center() - vec2(12.0, 0.0),
                Align2::RIGHT_CENTER,
                "gate · NAM amp · cab IR · EQ",
                theme::regular(11.0),
                TEXT_DIM,
            );
            if resp
                .on_hover_text(
                    "A whole guitar tone in one slot: gate, amp model, cabinet impulse response, EQ and level",
                )
                .clicked()
            {
                app.add_guitar_rig(track_id);
                app.view.plugin_browser = false;
            }
            *y += 36.0;
        }
        for builtin in scythe_engine::builtin::Builtin::ALL {
            let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 32.0));
            let resp = ui.allocate_rect(r, Sense::click());
            resp.widget_info(|| widgets::button_info(ui, builtin.label()));
            painter.rect_filled(r, CornerRadius::same(10), if resp.hovered() { RAISED_HI } else { RAISED });
            painter.text(
                r.left_center() + vec2(12.0, 0.0),
                Align2::LEFT_CENTER,
                builtin.label(),
                theme::regular(12.0),
                TEXT,
            );
            painter.text(
                r.right_center() - vec2(12.0, 0.0),
                Align2::RIGHT_CENTER,
                if builtin.is_instrument() { "built-in instrument" } else { "built in" },
                theme::regular(11.0),
                TEXT_DIM,
            );
            if resp.clicked() {
                add_to_target(app, track_id, builtin.slot());
                app.view.plugin_browser = false;
            }
            *y += 36.0;
        }
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 32.0));
        let resp = ui.allocate_rect(r, Sense::click());
        resp.widget_info(|| widgets::button_info(ui, "Neural Amp Modeler"));
        painter.rect_filled(r, CornerRadius::same(10), if resp.hovered() { RAISED_HI } else { RAISED });
        painter.text(
            r.left_center() + vec2(12.0, 0.0),
            Align2::LEFT_CENTER,
            "Neural Amp Modeler",
            theme::regular(12.0),
            TEXT,
        );
        painter.text(
            r.right_center() - vec2(12.0, 0.0),
            Align2::RIGHT_CENTER,
            "built in",
            theme::regular(11.0),
            TEXT_DIM,
        );
        if resp.clicked() {
            app.add_nam_slot(track_id);
            app.view.plugin_browser = false;
        }
        *y += 36.0;
        if scanning.is_none() && plugins.is_empty() {
            painter.text(
                pos2(inner.left() + 4.0, *y + 14.0),
                Align2::LEFT_CENTER,
                "No CLAP, LV2 or VST3 plugins found",
                theme::regular(11.0),
                TEXT_DIM,
            );
            *y += 36.0;
        }
        for plugin in plugins {
            let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 32.0));
            let resp = ui.allocate_rect(r, Sense::click());
            resp.widget_info(|| widgets::button_info(ui, &plugin.label()));
            painter.rect_filled(r, CornerRadius::same(10), if resp.hovered() { RAISED_HI } else { RAISED });
            let label = widgets::truncate(ui, &plugin.label(), &theme::regular(12.0), r.width() - 70.0);
            painter.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, label, theme::regular(12.0), TEXT);
            painter.text(
                r.right_center() - vec2(12.0, 0.0),
                Align2::RIGHT_CENTER,
                plugin.format(),
                theme::regular(11.0),
                TEXT_DIM,
            );
            if resp.clicked() {
                add_to_target(app, track_id, plugin.slot());
                app.view.plugin_browser = false;
            }
            *y += 36.0;
        }
        let failures = app.engine.fx().catalog().snapshot().failures;
        if scanning.is_none() && !failures.is_empty() {
            let text = match failures.len() {
                1 => "1 plugin failed to load".to_owned(),
                n => format!("{n} plugins failed to load"),
            };
            let tip = failures
                .iter()
                .map(|f| format!("{} {}: {}", f.format, f.path.display(), f.reason))
                .collect::<Vec<_>>()
                .join("\n");
            let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width() - 84.0, 24.0));
            ui.allocate_rect(r, Sense::hover())
                .on_hover_text(tip)
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text.as_str()));
            painter.text(
                pos2(inner.left() + 4.0, *y + 12.0),
                Align2::LEFT_CENTER,
                text,
                theme::regular(11.0),
                TEXT_DIM,
            );
            let pill = Rect::from_min_size(pos2(inner.right() - 76.0, *y + 1.0), vec2(76.0, 22.0));
            if text_pill(ui, pill, "Rescan", theme::regular(11.0), BG, TEXT_MID)
                .on_hover_text("Check every plugin file again, also the ones that failed")
                .clicked()
            {
                app.engine.fx().catalog().rescan(true);
            }
            *y += 28.0;
        }
        *y += 8.0;
    }
}

/// Short marks for how a slot sits in its chain: parallel, wet share, delta, offline.
fn chain_marks(fx: &FxSlot) -> String {
    let mut out = String::new();
    match fx.parallel() {
        Parallel::Serial => {}
        Parallel::Audio => out.push_str(" · parallel"),
        Parallel::MergeMidi => out.push_str(" · parallel, MIDI merged"),
    }
    let (wet, delta) = fx.wet();
    if delta {
        out.push_str(" · delta");
    } else if wet < 1.0 {
        out.push_str(&format!(" · wet {:.0}%", wet * 100.0));
    }
    if fx.offline() {
        out.push_str(" · offline");
    }
    out
}

fn add_to_target(app: &mut ScytheApp, track_id: TrackId, slot: FxSlot) {
    match app.view.fx_target {
        FxTarget::Track => app.edit("Add plugin", |p| p.track_mut(track_id).unwrap().fx.push(slot)),
        FxTarget::Input => app.edit("Add input plugin", |p| {
            let t = p.track_mut(track_id).unwrap();
            let mut chain = t.input_fx();
            chain.push(slot);
            t.set_input_fx(&chain);
        }),
        FxTarget::Monitor => {
            let mut chain = app.monitor_fx();
            chain.push(slot);
            app.set_monitor_fx(chain);
        }
    }
}

/// Wet/dry, parallel, offline and container entries for a slot's context menu.
fn slot_chain_menu(app: &mut ScytheApp, ui: &mut Ui, track_id: TrackId, i: usize) {
    let Some(fx) = app.project.track(track_id).and_then(|t| t.fx.get(i)).cloned() else { return };
    let edit = |app: &mut ScytheApp, label: &str, f: &dyn Fn(&mut FxSlot)| {
        app.edit(label, |p| {
            if let Some(s) = p.track_mut(track_id).and_then(|t| t.fx.get_mut(i)) {
                f(s);
            }
        });
    };
    let (wet, delta) = fx.wet();
    let mut percent = wet * 100.0;
    let slider = ui.add(egui::Slider::new(&mut percent, 0.0..=100.0).suffix(" % wet").fixed_decimals(0));
    if slider.changed() {
        edit(app, "FX wet/dry", &|s| s.set_wet(percent / 100.0, delta));
    }
    let mut d = delta;
    if ui.checkbox(&mut d, "Delta solo").on_hover_text("Hear only the difference the effect makes").changed() {
        edit(app, "FX delta solo", &|s| s.set_wet(wet, d));
    }
    ui.add_enabled_ui(i > 0, |ui| {
        let mut par = fx.parallel() != Parallel::Serial;
        if ui
            .checkbox(&mut par, "Run in parallel with previous")
            .on_hover_text("Takes the same input as the effect before it; their outputs are summed")
            .changed()
        {
            let mode = if par { Parallel::Audio } else { Parallel::Serial };
            edit(app, "FX parallel", &|s| s.set_parallel(mode));
        }
        let mut merge = fx.parallel() == Parallel::MergeMidi;
        if ui.add_enabled(par, egui::Checkbox::new(&mut merge, "Merge its MIDI output")).changed() {
            let mode = if merge { Parallel::MergeMidi } else { Parallel::Audio };
            edit(app, "FX parallel", &|s| s.set_parallel(mode));
        }
    });
    let mut offline = fx.offline();
    if ui.checkbox(&mut offline, "Offline").on_hover_text("Unload the plugin; audio passes through").changed() {
        edit(app, "Toggle FX offline", &|s| s.set_offline(offline));
    }
    if let Some(mut cfg) = fx.container_config() {
        let before = cfg;
        ui.horizontal(|ui| {
            ui.label("Channels");
            ui.add(egui::DragValue::new(&mut cfg.channels).range(2..=64));
            ui.label("in");
            ui.add(egui::DragValue::new(&mut cfg.inputs).range(0..=cfg.channels));
            ui.label("out");
            ui.add(egui::DragValue::new(&mut cfg.outputs).range(0..=cfg.channels));
        });
        if cfg != before {
            cfg.inputs = cfg.inputs.min(cfg.channels);
            cfg.outputs = cfg.outputs.min(cfg.channels);
            edit(app, "Container channels", &|s| s.set_container_config(cfg));
        }
        for (output, label) in [(false, "Input pins"), (true, "Output pins")] {
            ui.menu_button(label, |ui| {
                let count = if output { cfg.outputs } else { cfg.inputs } as usize;
                let mut masks = fx.listed_pins(output).unwrap_or_default();
                let from = masks.len();
                masks.extend((from..count).map(|p| 1u64 << p));
                masks.truncate(count);
                let mut changed = false;
                egui::Grid::new(("pins", track_id, i, output)).show(ui, |ui| {
                    ui.label("");
                    for c in 0..2u32.max(app.project.track(track_id).map_or(2, |t| t.channels)) {
                        ui.label(format!("{}", c + 1));
                    }
                    ui.end_row();
                    for (pin, mask) in masks.iter_mut().enumerate() {
                        ui.label(format!("Pin {}", pin + 1));
                        for c in 0..2u32.max(app.project.track(track_id).map_or(2, |t| t.channels)) {
                            let mut on = *mask & (1 << c) != 0;
                            if ui.checkbox(&mut on, "").changed() {
                                *mask ^= 1 << c;
                                changed = true;
                            }
                        }
                        ui.end_row();
                    }
                });
                if changed {
                    edit(app, "Container pins", &|s| s.set_listed_pins(output, &masks));
                }
            });
        }
    } else {
        let containers: Vec<(usize, String)> = app
            .project
            .track(track_id)
            .map(|t| {
                t.fx.iter().enumerate().filter(|(_, s)| s.is_container()).map(|(k, s)| (k, s.name.clone())).collect()
            })
            .unwrap_or_default();
        ui.add_enabled_ui(!containers.is_empty(), |ui| {
            ui.menu_button("Move into container", |ui| {
                for (k, name) in &containers {
                    if ui.button(format!("{} ({})", name, k + 1)).clicked() {
                        app.edit("Move FX into container", |p| {
                            let fx = &mut p.track_mut(track_id).unwrap().fx;
                            let slot = fx.remove(i);
                            let c = if i < *k { k - 1 } else { *k };
                            let mut children = fx[c].container_children();
                            children.push(slot);
                            fx[c].set_container_children(&children);
                        });
                        ui.close();
                    }
                }
            });
        });
        if ui.button("Wrap in container").clicked() {
            app.edit("Wrap FX in container", |p| {
                let fx = &mut p.track_mut(track_id).unwrap().fx;
                let slot = fx.remove(i);
                let mut c = FxSlot::container();
                c.set_container_children(&[slot]);
                fx.insert(i, c);
            });
            ui.close();
        }
    }
}

/// The effects inside container `i`, indented under its row, each with a bypass switch and a
/// menu to move it out or run it in parallel. Returns the height used.
fn container_rows(
    app: &mut ScytheApp,
    ui: &mut Ui,
    painter: &egui::Painter,
    inner: Rect,
    top: f32,
    track_id: TrackId,
    i: usize,
) -> f32 {
    let Some(fx) = app.project.track(track_id).and_then(|t| t.fx.get(i)).cloned() else { return 0.0 };
    let children = fx.container_children();
    let mut y = top;
    let edit_children = |app: &mut ScytheApp, label: &str, f: &dyn Fn(&mut Vec<FxSlot>)| {
        app.edit(label, |p| {
            if let Some(s) = p.track_mut(track_id).and_then(|t| t.fx.get_mut(i)) {
                let mut c = s.container_children();
                f(&mut c);
                s.set_container_children(&c);
            }
        });
    };
    for (k, child) in children.iter().enumerate() {
        let r = Rect::from_min_size(pos2(inner.left() + 24.0, y), vec2(inner.width() - 24.0, 30.0));
        painter.rect_filled(r, CornerRadius::same(10), RAISED);
        let (short, _) = split_plugin_name(&child.name);
        let text = format!("{short}{}", chain_marks(child));
        let edit = crate::ui::fx_editor::kind_at(app, &FxOwner::Track(track_id), child, &[i, k]).is_some();
        let text = widgets::truncate(ui, &text, &theme::regular(12.0), r.width() - if edit { 124.0 } else { 70.0 });
        painter.text(
            r.left_center() + vec2(12.0, 0.0),
            Align2::LEFT_CENTER,
            text,
            theme::regular(12.0),
            if child.enabled { TEXT } else { TEXT_DIM },
        );
        let row = ui.interact(r, Id::unique(("fx-child", track_id, i, k)), Sense::click());
        row.context_menu(|ui| {
            let mut par = child.parallel() != Parallel::Serial;
            if ui.add_enabled(k > 0, egui::Checkbox::new(&mut par, "Run in parallel with previous")).changed() {
                let mode = if par { Parallel::Audio } else { Parallel::Serial };
                edit_children(app, "FX parallel", &|c| c[k].set_parallel(mode));
            }
            let (wet, delta) = child.wet();
            let mut percent = wet * 100.0;
            if ui.add(egui::Slider::new(&mut percent, 0.0..=100.0).suffix(" % wet").fixed_decimals(0)).changed() {
                edit_children(app, "FX wet/dry", &|c| c[k].set_wet(percent / 100.0, delta));
            }
            if ui.button("Expose first parameter on the container").clicked() {
                app.edit("Map container parameter", |p| {
                    if let Some(s) = p.track_mut(track_id).and_then(|t| t.fx.get_mut(i)) {
                        s.add_container_param(k, 0);
                    }
                });
                ui.close();
            }
            if ui.button("Move out of container").clicked() {
                app.edit("Move FX out of container", |p| {
                    let fx = &mut p.track_mut(track_id).unwrap().fx;
                    let mut c = fx[i].container_children();
                    let slot = c.remove(k);
                    fx[i].set_container_children(&c);
                    fx.insert(i + 1, slot);
                });
                ui.close();
            }
            if ui.button("Remove plugin").clicked() {
                edit_children(app, "Remove plugin", &|c| {
                    c.remove(k);
                });
                ui.close();
            }
        });
        editor_pill(app, ui, r, &FxOwner::Track(track_id), &[i, k], edit);
        let sw = Rect::from_min_size(pos2(r.right() - 44.0, r.center().y - 9.0), vec2(30.0, 18.0));
        if switch(ui, sw, child.enabled, ACCENT).on_hover_text("Bypass").clicked() {
            edit_children(app, "Toggle FX bypass", &|c| c[k].enabled = !c[k].enabled);
        }
        y += 34.0;
        if row.clicked() {
            toggle_params(app, FxOwner::Track(track_id), vec![i, k]);
        }
        y += params_if_expanded(app, ui, painter, inner, y, &FxOwner::Track(track_id), &[i, k]);
    }
    if children.is_empty() {
        painter.text(
            pos2(inner.left() + 28.0, y + 10.0),
            Align2::LEFT_CENTER,
            "Empty: move effects in from their menu",
            theme::regular(11.0),
            TEXT_DIM,
        );
        y += 26.0;
    }
    y - top + 4.0
}

/// An "Edit" pill on a short effect row (left of its bypass switch) for a stock effect with a
/// graphical editor (`shown`). Drawn after the row takes its clicks, so the pill gets its own.
fn editor_pill(app: &mut ScytheApp, ui: &mut Ui, row: Rect, owner: &FxOwner, path: &[usize], shown: bool) {
    if !shown {
        return;
    }
    let open = crate::ui::fx_editor::is_open_at(app, owner, path);
    let pill = Rect::from_min_size(pos2(row.right() - 96.0, row.center().y - 9.0), vec2(44.0, 18.0));
    let (bg, fg) = if open { (ACCENT, BG) } else { (BG, TEXT_DIM) };
    if text_pill(ui, pill, "Edit", theme::regular(11.0), bg, fg)
        .on_hover_text(if open { "Close the editor" } else { "Open the graphical editor" })
        .clicked()
    {
        crate::ui::fx_editor::toggle_at(app, owner, path);
    }
}

/// The record input chain of the track, or the monitoring chain, as a short list under the
/// track's effects.
fn side_chain_rows(
    app: &mut ScytheApp,
    ui: &mut Ui,
    painter: &egui::Painter,
    inner: Rect,
    y: &mut f32,
    track_id: TrackId,
    which: FxTarget,
) {
    let (title, slots) = match which {
        FxTarget::Input => ("Input FX", app.project.track(track_id).map(|t| t.input_fx()).unwrap_or_default()),
        FxTarget::Monitor => ("Monitoring FX · device only", app.monitor_fx()),
        FxTarget::Track => return,
    };
    if slots.is_empty() {
        return;
    }
    painter.text(pos2(inner.left() + 4.0, *y + 10.0), Align2::LEFT_CENTER, title, theme::semibold(11.0), TEXT_DIM);
    *y += 22.0;
    let set = |app: &mut ScytheApp, chain: Vec<FxSlot>| match which {
        FxTarget::Input => app.edit("Edit input FX", |p| p.track_mut(track_id).unwrap().set_input_fx(&chain)),
        _ => app.set_monitor_fx(chain),
    };
    for (k, slot) in slots.iter().enumerate() {
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 30.0));
        painter.rect_filled(r, CornerRadius::same(10), RAISED);
        let (short, _) = split_plugin_name(&slot.name);
        let owner = match which {
            FxTarget::Input => FxOwner::Input(track_id),
            _ => FxOwner::Monitor,
        };
        let edit = crate::ui::fx_editor::kind_at(app, &owner, slot, &[k]).is_some();
        let text = widgets::truncate(ui, &short, &theme::regular(12.0), r.width() - if edit { 124.0 } else { 70.0 });
        painter.text(
            r.left_center() + vec2(12.0, 0.0),
            Align2::LEFT_CENTER,
            text,
            theme::regular(12.0),
            if slot.enabled { TEXT } else { TEXT_DIM },
        );
        let row = ui.interact(r, Id::unique(("fx-side", track_id, title, k)), Sense::click());
        row.context_menu(|ui| {
            if ui.button("Remove plugin").clicked() {
                let mut chain = slots.clone();
                chain.remove(k);
                set(app, chain);
                ui.close();
            }
        });
        editor_pill(app, ui, r, &owner, &[k], edit);
        let sw = Rect::from_min_size(pos2(r.right() - 44.0, r.center().y - 9.0), vec2(30.0, 18.0));
        if switch(ui, sw, slot.enabled, ACCENT).on_hover_text("Bypass").clicked() {
            let mut chain = slots.clone();
            chain[k].enabled = !chain[k].enabled;
            set(app, chain);
        }
        *y += 34.0;
        if row.clicked() {
            toggle_params(app, owner.clone(), vec![k]);
        }
        *y += params_if_expanded(app, ui, painter, inner, *y, &owner, &[k]);
    }
    *y += 6.0;
}

fn envelopes_tab(
    app: &mut ScytheApp,
    ui: &mut Ui,
    painter: &egui::Painter,
    inner: Rect,
    y: &mut f32,
    track_id: TrackId,
) {
    let track = settings_of(app, track_id);
    for kind in EnvelopeKind::ALL {
        let env = track.envelope(kind);
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), ROW_H));
        painter.rect_filled(r, CornerRadius::same(12), RAISED);
        let on = env.is_some_and(|e| e.active);
        painter.text(
            pos2(r.left() + 14.0, r.center().y - 8.0),
            Align2::LEFT_CENTER,
            kind.label(),
            theme::semibold(13.0),
            if on { TEXT } else { TEXT_DIM },
        );
        let detail = match env {
            Some(e) if !e.points.is_empty() => format!("{} points", e.points.len()),
            Some(_) => "no points".to_owned(),
            None => "off".to_owned(),
        };
        painter.text(
            pos2(r.left() + 14.0, r.center().y + 9.0),
            Align2::LEFT_CENTER,
            detail,
            theme::regular(11.0),
            TEXT_DIM,
        );
        let sw = Rect::from_min_size(pos2(r.right() - 12.0 - 36.0, r.center().y - 11.0), vec2(36.0, 22.0));
        if switch(ui, sw, on, ACCENT).on_hover_text("Active").clicked() {
            let cursor = app.position();
            app.edit("Toggle envelope", |p| {
                let t = p.track_mut(track_id).unwrap();
                let fresh = t.envelope(kind).is_none_or(|e| e.points.is_empty());
                // The envelope multiplies with the fader, so a new volume envelope takes over the
                // fader level to keep the track sounding the same.
                let base = match kind {
                    EnvelopeKind::Volume if fresh => std::mem::replace(&mut t.volume, 1.0),
                    _ => kind.neutral(),
                };
                let e = t.envelope_mut(kind);
                e.active = !on;
                e.visible = !on;
                if fresh {
                    e.points.push(scythe_core::EnvPoint::new(cursor.max(0.0), base));
                }
            });
        }
        if env.is_some_and(|e| !e.points.is_empty()) {
            let clear = Rect::from_min_size(pos2(sw.left() - 64.0, r.center().y - 12.0), vec2(56.0, 24.0));
            if text_pill(ui, clear, "Clear", theme::semibold(11.0), BG, TEXT_DIM).clicked() {
                app.edit("Clear envelope", |p| p.track_mut(track_id).unwrap().envelopes.retain(|e| e.kind != kind));
            }
        }
        *y += ROW_H + 6.0;
    }
    painter.text(
        pos2(inner.left(), *y + 10.0),
        Align2::LEFT_CENTER,
        "Double-click a lane to add points, drag to move, right-click to delete",
        theme::regular(11.0),
        TEXT_DIM,
    );
    *y += 30.0;
}

const PARAM_ROW: f32 = 32.0;

fn toggle_params(app: &mut ScytheApp, owner: FxOwner, path: Vec<usize>) {
    let key = Some((owner, path));
    app.view.expanded_fx = if app.view.expanded_fx == key { None } else { key };
}

/// The parameter rows of the effect at `path` in `owner`'s chain when they are expanded; returns
/// the height used.
fn params_if_expanded(
    app: &mut ScytheApp,
    ui: &mut Ui,
    painter: &egui::Painter,
    inner: Rect,
    y: f32,
    owner: &FxOwner,
    path: &[usize],
) -> f32 {
    let open = app.view.expanded_fx.as_ref().is_some_and(|(o, p)| o == owner && p == path);
    if open { fx_params(app, ui, painter, inner, y, owner, path) } else { 0.0 }
}

use crate::ui::fx_editor::{chain_slots, slot_at};

/// Parameters of the running effect at `path` in `owner`'s chain as draggable rows; returns the
/// height used.
fn fx_params(
    app: &mut ScytheApp,
    ui: &mut Ui,
    painter: &egui::Painter,
    inner: Rect,
    y: f32,
    owner: &FxOwner,
    path: &[usize],
) -> f32 {
    let slots = chain_slots(app, owner);
    let Some(slot) = slot_at(&slots, path) else { return 0.0 };
    // Modulation and learn address a track's own top-level effects.
    let track_fx = match (owner, path) {
        (FxOwner::Track(t), [index]) => Some((*t, *index)),
        _ => None,
    };
    let indent = 16.0 + 24.0 * (path.len() - 1) as f32;
    let Some(inst) = app.engine.fx().instance_at(owner, &slots, path) else {
        painter.text(
            pos2(inner.left() + indent - 4.0, y + 10.0),
            Align2::LEFT_CENTER,
            "No parameters: not running",
            theme::regular(11.0),
            TEXT_DIM,
        );
        return 26.0;
    };
    let params = inst.with(|e| e.params()).unwrap_or_default();
    let ids: Vec<u32> = params.iter().map(|p| p.id).collect();
    let params: Vec<_> = params.into_iter().zip(inst.param_values(&ids)).collect();
    if params.is_empty() {
        painter.text(
            pos2(inner.left() + indent - 4.0, y + 10.0),
            Align2::LEFT_CENTER,
            "This plugin exposes no parameters",
            theme::regular(11.0),
            TEXT_DIM,
        );
        return 26.0;
    }
    let mut at = y;
    for (position, (p, value)) in params.into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(inner.left() + indent, at), vec2(inner.width() - indent, PARAM_ROW));
        let param = crate::ui::modulation::reaper_index(&slot, p.id, position);
        let (v, text) = value.unwrap_or((p.default, String::new()));
        let name = widgets::truncate(ui, &p.name, &theme::regular(12.0), r.width() - 130.0);
        let resp = ui.interact(r, Id::unique(("fx-param", owner, path, p.id)), Sense::click_and_drag());
        painter.rect_filled(
            r,
            CornerRadius::same(10),
            if resp.hovered() || resp.dragged() { RAISED_HI } else { RAISED },
        );
        let span = (p.max - p.min).max(1e-9);
        let frac =
            if p.log && p.min > 0.0 { (v.max(p.min) / p.min).ln() / (p.max / p.min).ln() } else { (v - p.min) / span }
                .clamp(0.0, 1.0) as f32;
        let bar = Rect::from_min_size(r.left_bottom() - vec2(0.0, 3.0), vec2(r.width() * frac, 3.0));
        painter.rect_filled(bar, CornerRadius::same(2), ACCENT);
        painter.text(r.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, name, theme::regular(12.0), TEXT);
        let value_right = if track_fx.is_some() { 34.0 } else { 10.0 };
        painter.text(
            r.right_center() - vec2(value_right, 0.0),
            Align2::RIGHT_CENTER,
            text,
            theme::mono(11.0),
            TEXT_DIM,
        );
        if let Some((track_id, index)) = track_fx {
            let mod_rect = Rect::from_center_size(r.right_center() - vec2(16.0, 0.0), vec2(20.0, 18.0));
            let controlled = crate::ui::modulation::has_controls(&slot, param);
            let mod_btn = widgets::text_pill(
                ui,
                mod_rect,
                "~",
                theme::mono(11.0),
                if controlled { ACCENT } else { RAISED_HI },
                if controlled { BG } else { TEXT_DIM },
            )
            .on_hover_text("Modulation, link and MIDI/OSC learn");
            let open_mod = mod_btn.clicked();
            resp.context_menu(|ui| {
                if ui.button("Parameter modulation, link and learn…").clicked() {
                    app.view.modulation = Some(crate::ui::modulation::ModWindow::new(track_id, index, param));
                    ui.close();
                }
            });
            if open_mod {
                app.view.modulation = Some(crate::ui::modulation::ModWindow::new(track_id, index, param));
            }
        }
        if resp.dragged() {
            let step = resp.drag_delta().x as f64 / r.width() as f64;
            let nv = if p.log && p.min > 0.0 {
                (v.max(p.min).ln() + step * (p.max / p.min).ln()).exp()
            } else {
                v + step * span
            }
            .clamp(p.min, p.max);
            app.fx_gesture(&format!("Adjust {}", p.name), &inst, |e| e.set_param(p.id, nv));
        }
        if resp.drag_stopped() {
            app.end_gesture();
        }
        if resp.double_clicked() {
            app.fx_edit(&format!("Reset {}", p.name), &inst, |e| e.set_param(p.id, p.default));
        }
        at += PARAM_ROW + 4.0;
    }
    at - y + 4.0
}

/// REAPER stores plugin names as `VST3: Name (Vendor)`; show the name and keep the rest as detail.
/// Stock plugins Scythe implements show its own name.
fn split_plugin_name(full: &str) -> (String, String) {
    let shown = scythe_engine::stock::shown_name(full);
    if shown != full {
        return (shown.into_owned(), "built in".to_owned());
    }
    match full.split_once(": ") {
        Some((kind, rest)) => (rest.to_owned(), kind.to_owned()),
        None => (full.to_owned(), "plugin".to_owned()),
    }
}

fn sends_tab(app: &mut ScytheApp, ui: &mut Ui, painter: &egui::Painter, inner: Rect, y: &mut f32, track_id: TrackId) {
    let track = settings_of(app, track_id);
    // Hardware MIDI output: click cycles through none and every output port.
    painter.text(pos2(inner.left(), *y + 12.0), Align2::LEFT_CENTER, "MIDI out", theme::semibold(12.0), TEXT_DIM);
    let outputs: Vec<u8> = app.midi_devices.outputs.iter().filter(|p| p.present).map(|p| p.number).collect();
    let label = match track.midi_out {
        None => "None".to_owned(),
        Some((dev, _)) => {
            app.midi_devices.output(dev).map_or_else(|| format!("Device {}", dev + 1), |p| p.label().to_owned())
        }
    };
    let pill = Rect::from_min_size(pos2(inner.right() - 170.0, *y), vec2(170.0, 24.0));
    let label = widgets::truncate(ui, &label, &theme::mono(10.0), pill.width() - 16.0);
    if text_pill(ui, pill, &label, theme::mono(10.0), BG, if track.midi_out.is_some() { TEXT } else { TEXT_DIM })
        .on_hover_text("Where this track's MIDI goes besides its instrument (click to change)")
        .clicked()
    {
        let at = track.midi_out.and_then(|(dev, _)| outputs.iter().position(|&n| n == dev));
        let next = match (track.midi_out, at) {
            (None, _) => outputs.first().map(|&n| (n, 0)),
            (Some((_, ch)), Some(i)) if i + 1 < outputs.len() => Some((outputs[i + 1], ch)),
            _ => None,
        };
        app.edit("Set MIDI hardware output", |p| p.track_mut(track_id).unwrap().midi_out = next);
    }
    *y += 36.0;
    // Track channels: click for more, right-click for fewer.
    painter.text(pos2(inner.left(), *y + 12.0), Align2::LEFT_CENTER, "Track channels", theme::semibold(12.0), TEXT_DIM);
    let pill = Rect::from_min_size(pos2(inner.right() - 70.0, *y), vec2(70.0, 24.0));
    let resp = text_pill(ui, pill, &track.channels.to_string(), theme::mono(11.0), BG, TEXT)
        .on_hover_text("Audio channels of this track (click for more, right-click for fewer)");
    const CHANNELS: [u32; 7] = [2, 4, 6, 8, 12, 16, 32];
    let at = CHANNELS.iter().position(|&c| c >= track.channels).unwrap_or(0);
    let next = if resp.clicked() {
        Some(CHANNELS[(at + 1).min(CHANNELS.len() - 1)])
    } else if resp.secondary_clicked() {
        Some(CHANNELS[at.saturating_sub(1)])
    } else {
        None
    };
    if let Some(n) = next.filter(|&n| n != track.channels) {
        app.edit("Set track channels", |p| p.track_mut(track_id).unwrap().channels = n);
    }
    *y += 36.0;
    painter.text(pos2(inner.left(), *y + 8.0), Align2::LEFT_CENTER, "Sends", theme::semibold(12.0), TEXT_DIM);
    *y += 24.0;
    for (i, s) in track.sends.iter().enumerate() {
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), ROW_H));
        painter.rect_filled(r, CornerRadius::same(12), RAISED);
        let dest = app.project.track(s.dest).map_or("?".to_owned(), |t| t.name.clone());
        painter.text(
            pos2(r.left() + 12.0, r.center().y - 8.0),
            Align2::LEFT_CENTER,
            widgets::truncate(ui, &dest, &theme::regular(13.0), r.width() - 210.0),
            theme::regular(13.0),
            TEXT,
        );
        let mode = Rect::from_min_size(pos2(r.left() + 8.0, r.center().y + 2.0), vec2(110.0, 16.0));
        if mode_pill(ui, painter, mode, s.mode, ("send-mode", track_id, i)) {
            let next = next_mode(s.mode);
            app.edit("Set send mode", |p| p.track_mut(track_id).unwrap().sends[i].mode = next);
        }
        // MIDI: off, audio and MIDI, MIDI only; right-click moves it to the next channel.
        let midi = s.midi();
        let midi_label = match (midi.enabled, s.src_channels >= 0) {
            (false, _) => "No MIDI".to_owned(),
            (true, audio) => {
                let ch = midi.dst_channel.map_or(String::new(), |c| format!("→{}", c + 1));
                format!("{}{ch}", if audio { "+MIDI" } else { "MIDI" })
            }
        };
        let midi_pill = Rect::from_min_size(pos2(r.left() + 124.0, r.center().y + 2.0), vec2(64.0, 16.0));
        let resp =
            text_pill(ui, midi_pill, &midi_label, theme::mono(9.0), BG, if midi.enabled { ACCENT } else { TEXT_DIM })
                .on_hover_text(
                    "MIDI this send carries (click: none, audio and MIDI, MIDI only; right-click: destination channel)",
                );
        if resp.clicked() {
            let (enabled, src) = match (midi.enabled, s.src_channels >= 0) {
                (false, _) => (true, s.src_channels.max(0)),
                (true, true) => (true, -1),
                (true, false) => (false, 0),
            };
            app.edit("Set send MIDI", |p| {
                let send = &mut p.track_mut(track_id).unwrap().sends[i];
                send.set_midi(SendMidi { enabled, ..if midi.enabled { midi } else { SendMidi::ALL } });
                send.src_channels = src;
            });
        }
        if resp.secondary_clicked() && midi.enabled {
            let dst_channel = match midi.dst_channel {
                None => Some(0),
                Some(15) => None,
                Some(c) => Some(c + 1),
            };
            app.edit("Set send MIDI", |p| {
                p.track_mut(track_id).unwrap().sends[i].set_midi(SendMidi { dst_channel, ..midi })
            });
        }
        // Channels: source pair → destination pair.
        let dest_channels = app.project.track(s.dest).map_or(2, |t| t.channels);
        let (src, dst) = ((s.src_channels & 1023) as u32, (s.dst_channels & 1023) as u32);
        let routing = Rect::from_min_size(pos2(r.right() - 190.0, r.center().y - 12.0), vec2(76.0, 24.0));
        let label = format!("{}/{}→{}/{}", src + 1, src + 2, dst + 1, dst + 2);
        let resp = text_pill(ui, routing, &label, theme::mono(10.0), BG, TEXT_DIM)
            .on_hover_text("Channels sent (right-click: source pair) and where they arrive (click: destination pair)");
        if resp.clicked() {
            let next = (dst + 2) % dest_channels.max(2);
            app.edit("Set send destination channels", |p| {
                p.track_mut(track_id).unwrap().sends[i].dst_channels = next as i64
            });
        }
        if resp.secondary_clicked() {
            let next = (src + 2) % track.channels.max(2);
            app.edit("Set send source channels", |p| {
                p.track_mut(track_id).unwrap().sends[i].src_channels = next as i64
            });
        }
        let val = Rect::from_min_size(pos2(r.right() - 108.0, r.center().y - 12.0), vec2(70.0, 24.0));
        widgets::label_pill(ui, val, &format!("{} dB", format_db(s.volume)), BG, if s.muted { TEXT_DIM } else { TEXT });
        let drag = ui
            .interact(val, Id::unique(("send-vol", track_id, i)), Sense::click_and_drag())
            .on_hover_text("Drag to set send level, double-click for 0 dB");
        if drag.dragged() {
            let db = scythe_core::units::gain_to_db(s.volume).max(-60.0) - drag.drag_delta().y as f64 * 0.25;
            let gain = if db <= -60.0 { 0.0 } else { scythe_core::units::db_to_gain(db.min(12.0)) };
            let (dest, before) = (s.dest, s.volume);
            let peers = app.selection_peers(track_id);
            app.gesture("Adjust send level", |p| {
                p.track_mut(track_id).unwrap().sends[i].volume = gain;
                for &k in &peers {
                    for send in p.tracks[k].sends.iter_mut().filter(|x| x.dest == dest) {
                        send.volume = follow_gain(send.volume, before, gain);
                    }
                }
            });
        }
        if drag.drag_stopped() {
            app.end_gesture();
        }
        if drag.double_clicked() {
            app.edit("Reset send level", |p| p.track_mut(track_id).unwrap().sends[i].volume = 1.0);
        }
        let del = Rect::from_min_size(pos2(r.right() - 32.0, r.center().y - 12.0), vec2(24.0, 24.0));
        if text_pill(ui, del, "×", theme::semibold(14.0), RAISED_HI, TEXT_DIM).on_hover_text("Remove send").clicked() {
            app.edit("Remove send", |p| {
                p.track_mut(track_id).unwrap().sends.remove(i);
            });
        }
        *y += ROW_H + 6.0;
    }

    let pick_id = Id::unique(("pick-send", track_id));
    let picking: bool = ui.data(|d| d.get_temp(pick_id)).unwrap_or(false);
    let add = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 40.0));
    let label = if picking { "Choose a destination" } else { "Add send" };
    if text_pill(ui, add, label, theme::semibold(12.0), if picking { RAISED_HI } else { RAISED }, TEXT).clicked() {
        ui.data_mut(|d| d.insert_temp(pick_id, !picking));
    }
    *y += 46.0;
    if picking {
        let candidates: Vec<(TrackId, String)> = app
            .project
            .tracks
            .iter()
            .filter(|t| t.id != track_id && !track.sends.iter().any(|s| s.dest == t.id))
            .map(|t| (t.id, t.name.clone()))
            .collect();
        for (dest, name) in candidates {
            let r = Rect::from_min_size(pos2(inner.left() + 8.0, *y), vec2(inner.width() - 16.0, 32.0));
            let resp = ui.allocate_rect(r, Sense::click());
            painter.rect_filled(r, CornerRadius::same(10), if resp.hovered() { RAISED_HI } else { BG });
            painter.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, name, theme::regular(12.0), TEXT);
            if resp.clicked() {
                app.edit("Add send", |p| p.track_mut(track_id).unwrap().sends.push(Send::new(dest)));
                ui.data_mut(|d| d.insert_temp(pick_id, false));
            }
            *y += 36.0;
        }
    }

    *y += 4.0;
    painter.text(pos2(inner.left(), *y + 8.0), Align2::LEFT_CENTER, "Receives", theme::semibold(12.0), TEXT_DIM);
    *y += 26.0;
    let receives: Vec<(String, f64)> = app
        .project
        .tracks
        .iter()
        .flat_map(|t| t.sends.iter().filter(|s| s.dest == track_id).map(move |s| (t.name.clone(), s.volume)))
        .collect();
    if receives.is_empty() {
        painter.text(pos2(inner.left(), *y + 6.0), Align2::LEFT_CENTER, "None", theme::regular(12.0), TEXT_DIM);
        *y += 20.0;
    }
    for (src, vol) in receives {
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 40.0));
        painter.rect_filled(r, CornerRadius::same(12), RAISED);
        let src = widgets::truncate(ui, &src, &theme::regular(13.0), r.width() - 100.0);
        painter.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, src, theme::regular(13.0), TEXT);
        painter.text(
            r.right_center() - vec2(12.0, 0.0),
            Align2::RIGHT_CENTER,
            format!("{} dB", format_db(vol)),
            theme::mono(12.0),
            TEXT_DIM,
        );
        *y += 46.0;
    }

    *y += 6.0;
    let main = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 40.0));
    painter.rect_filled(main, CornerRadius::same(12), RAISED);
    painter.text(
        main.left_center() + vec2(12.0, 0.0),
        Align2::LEFT_CENTER,
        "Send to parent / master",
        theme::regular(13.0),
        TEXT,
    );
    let sw = Rect::from_min_size(pos2(main.right() - 48.0, main.center().y - 11.0), vec2(36.0, 22.0));
    if switch(ui, sw, track.main_send, ACCENT).clicked() {
        app.edit("Toggle master/parent send", |p| p.track_mut(track_id).unwrap().main_send ^= true);
    }
    *y += 46.0;

    *y += 4.0;
    painter.text(
        pos2(inner.left(), *y + 8.0),
        Align2::LEFT_CENTER,
        "Hardware outputs",
        theme::semibold(12.0),
        TEXT_DIM,
    );
    *y += 26.0;
    let device_outs = crate::ui::channels::Channels::outputs(app);
    for (i, o) in track.hw_outs.iter().enumerate() {
        let r = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), ROW_H));
        painter.rect_filled(r, CornerRadius::same(12), RAISED);
        let out = Rect::from_min_size(pos2(r.left() + 8.0, r.center().y - 20.0), vec2(110.0, 22.0));
        let pick = (o.outputs().len() <= 2 && !o.is_rearoute()).then(|| (o.first_output(), o.is_mono()));
        let label = pick.map_or_else(|| o.label(), |p| device_outs.short(p));
        let label = widgets::truncate(ui, &label, &theme::mono(11.0), out.width() - 10.0);
        let hover = pick.map_or_else(|| o.label(), |p| device_outs.label(p));
        let resp = text_pill(ui, out, &label, theme::mono(11.0), BG, if o.muted { TEXT_DIM } else { TEXT })
            .on_hover_text(format!("{hover} (click to choose the device outputs)"));
        let mut chosen = None;
        egui::Popup::menu(&resp).show(|ui| chosen = device_outs.output_menu(ui, pick));
        if let Some((first, mono)) = chosen {
            let flags = o.dst_channels & !(1024 | 511);
            app.edit("Set hardware output", |p| {
                p.track_mut(track_id).unwrap().hw_outs[i].dst_channels =
                    flags | first as i64 | if mono { 1024 } else { 0 }
            });
        }
        let mode = Rect::from_min_size(pos2(r.left() + 8.0, r.center().y + 4.0), vec2(110.0, 16.0));
        if mode_pill(ui, painter, mode, o.mode, ("hw-mode", track_id, i)) {
            let next = next_mode(o.mode);
            app.edit("Set hardware output mode", |p| p.track_mut(track_id).unwrap().hw_outs[i].mode = next);
        }
        let val = Rect::from_min_size(pos2(r.right() - 108.0, r.center().y - 12.0), vec2(70.0, 24.0));
        widgets::label_pill(ui, val, &format!("{} dB", format_db(o.volume)), BG, if o.muted { TEXT_DIM } else { TEXT });
        let drag = ui
            .interact(val, Id::unique(("hw-vol", track_id, i)), Sense::click_and_drag())
            .on_hover_text("Drag to set the output level, double-click for 0 dB, right-click to mute");
        if drag.dragged() {
            let db = scythe_core::units::gain_to_db(o.volume).max(-60.0) - drag.drag_delta().y as f64 * 0.25;
            let gain = if db <= -60.0 { 0.0 } else { scythe_core::units::db_to_gain(db.min(12.0)) };
            app.gesture("Adjust hardware output level", |p| p.track_mut(track_id).unwrap().hw_outs[i].volume = gain);
        }
        if drag.drag_stopped() {
            app.end_gesture();
        }
        if drag.double_clicked() {
            app.edit("Reset hardware output level", |p| p.track_mut(track_id).unwrap().hw_outs[i].volume = 1.0);
        }
        if drag.secondary_clicked() {
            app.edit("Toggle hardware output mute", |p| p.track_mut(track_id).unwrap().hw_outs[i].muted ^= true);
        }
        let del = Rect::from_min_size(pos2(r.right() - 32.0, r.center().y - 12.0), vec2(24.0, 24.0));
        if text_pill(ui, del, "×", theme::semibold(14.0), RAISED_HI, TEXT_DIM).on_hover_text("Remove output").clicked()
        {
            app.edit("Remove hardware output", |p| {
                p.track_mut(track_id).unwrap().hw_outs.remove(i);
            });
        }
        *y += ROW_H + 6.0;
    }
    let add = Rect::from_min_size(pos2(inner.left(), *y), vec2(inner.width(), 40.0));
    if text_pill(ui, add, "Add hardware output", theme::semibold(12.0), RAISED, TEXT).clicked() {
        let first = app.project.next_free_output(2);
        app.edit("Add hardware output", |p| p.track_mut(track_id).unwrap().hw_outs.push(HwOut::stereo(first)));
    }
    *y += 46.0;
}

fn next_mode(mode: SendMode) -> SendMode {
    let at = SendMode::CHOICES.iter().position(|m| m.label() == mode.label()).unwrap_or(0);
    SendMode::CHOICES[(at + 1) % SendMode::CHOICES.len()]
}

/// A small clickable label naming where a send taps its track; returns whether it was clicked.
fn mode_pill(
    ui: &mut Ui,
    painter: &egui::Painter,
    r: Rect,
    mode: SendMode,
    salt: impl std::hash::Hash + std::fmt::Debug,
) -> bool {
    let resp =
        ui.interact(r, Id::unique(salt), Sense::click()).on_hover_text("Where the signal is taken (click to change)");
    let color = if resp.hovered() { TEXT } else { TEXT_DIM };
    painter.text(r.left_center() + vec2(4.0, 0.0), Align2::LEFT_CENTER, mode.label(), theme::regular(10.0), color);
    resp.clicked()
}

const ITEM_ROW: f32 = 40.0;
const ITEM_H: f32 = 16.0 + 30.0 + 10.0 * (ITEM_ROW + 6.0) + 10.0;

pub fn show(app: &mut ScytheApp, ui: &mut Ui, rect: Rect) {
    let item = app.sel.item.filter(|id| app.project.find_item(*id).is_some());
    let mut top = rect.top();
    let take_fx = item.and_then(|id| app.project.find_item(id)).and_then(|(_, i)| i.take()).map_or(0, |t| t.fx().len());
    let item_h = ITEM_H + take_fx as f32 * (ITEM_ROW + 6.0);
    if let Some(id) = item
        && rect.height() > item_h + 200.0
    {
        item_card(app, ui, Rect::from_min_size(rect.min, vec2(rect.width(), item_h)), id);
        top += item_h + 10.0;
    }
    track_card(app, ui, Rect::from_min_max(pos2(rect.left(), top), rect.max));
}

/// A row with a label and a value pill that opens a menu; returns the pill's response.
fn menu_row(ui: &mut Ui, painter: &egui::Painter, r: Rect, label: &str, value: &str, hint: &str) -> egui::Response {
    painter.rect_filled(r, CornerRadius::same(12), RAISED);
    painter.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, label, theme::regular(13.0), TEXT);
    let w = (r.width() - 110.0).clamp(100.0, 200.0);
    let pill = Rect::from_min_size(pos2(r.right() - 10.0 - w, r.center().y - 12.0), vec2(w, 24.0));
    let text = widgets::truncate(ui, value, &theme::regular(11.0), w - 12.0);
    text_pill(ui, pill, &text, theme::regular(11.0), BG, TEXT).on_hover_text(hint)
}

/// A row with a label and a value pill that changes the value when dragged horizontally.
/// Returns the drag distance in points while dragging.
fn drag_row(
    ui: &mut Ui,
    painter: &egui::Painter,
    r: Rect,
    label: &str,
    value: &str,
    hint: &str,
) -> (f32, egui::Response) {
    painter.rect_filled(r, CornerRadius::same(12), RAISED);
    painter.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, label, theme::regular(13.0), TEXT);
    let pill = Rect::from_min_size(pos2(r.right() - 110.0, r.center().y - 12.0), vec2(100.0, 24.0));
    let resp = ui.interact(pill, Id::unique(("drag-row", label)), Sense::click_and_drag()).on_hover_text(hint);
    painter.rect_filled(pill, CornerRadius::same(255), if resp.hovered() || resp.dragged() { RAISED_HI } else { BG });
    painter.text(pill.center(), Align2::CENTER_CENTER, value, theme::mono(12.0), TEXT);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    (if resp.dragged() { resp.drag_delta().x } else { 0.0 }, resp)
}

const FADE_SHAPES: [&str; 7] = ["linear", "fast start", "curve", "steep start", "steep end", "S-curve", "steep S"];

fn item_card(app: &mut ScytheApp, ui: &mut Ui, rect: Rect, id: scythe_core::ItemId) {
    let painter = ui.painter().clone();
    painter.rect_filled(rect, CornerRadius::same(18), PANEL);
    let inner = rect.shrink(16.0);
    let Some((_, item)) = app.project.find_item(id) else { return };
    let item = item.clone();
    let title = if item.name().is_empty() { "Item".to_owned() } else { format!("Item · {}", item.name()) };
    let title = widgets::truncate(ui, &title, &theme::semibold(15.0), inner.width() - 70.0);
    painter.text(inner.left_top() + vec2(0.0, 12.0), Align2::LEFT_CENTER, title, theme::semibold(15.0), TEXT);
    if item.takes.len() > 1 {
        painter.text(
            pos2(inner.right(), inner.top() + 12.0),
            Align2::RIGHT_CENTER,
            format!("take {}/{}", item.active_take + 1, item.takes.len()),
            theme::mono(11.0),
            TEXT_DIM,
        );
    }
    let mut y = inner.top() + 30.0;
    let mut row = || {
        let r = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), ITEM_ROW));
        y += ITEM_ROW + 6.0;
        r
    };
    let edit_item = |app: &mut ScytheApp, label: &str, f: &dyn Fn(&mut scythe_core::Item)| {
        app.gesture(label, |p| {
            if let Some(it) = p.tracks.iter_mut().find_map(|t| t.item_mut(id)) {
                f(it);
            }
        });
    };

    let (dx, resp) = drag_row(
        ui,
        &painter,
        row(),
        "Volume",
        &format!("{} dB", format_db(item.volume)),
        "Drag to change, double-click for 0 dB",
    );
    if dx != 0.0 {
        let db = (scythe_core::units::gain_to_db(item.volume).max(-60.0) + dx as f64 * 0.1).clamp(-60.0, 24.0);
        edit_item(app, "Item volume", &|it| it.volume = scythe_core::units::db_to_gain(db));
    }
    if resp.double_clicked() {
        edit_item(app, "Item volume", &|it| it.volume = 1.0);
    }
    if resp.drag_stopped() || resp.double_clicked() {
        app.end_gesture();
    }

    for (fade_out, label) in [(false, "Fade in"), (true, "Fade out")] {
        let fade = if fade_out { item.fade_out } else { item.fade_in };
        let r = row();
        let (dx, resp) =
            drag_row(ui, &painter, r, label, &format!("{:.3} s", fade.length), "Drag to change the length");
        if dx != 0.0 {
            let len = (fade.length + dx as f64 * 0.005).clamp(0.0, item.length);
            edit_item(app, label, &|it| if fade_out { it.fade_out.length = len } else { it.fade_in.length = len });
        }
        if resp.drag_stopped() {
            app.end_gesture();
        }
        let shape =
            Rect::from_min_size(pos2(r.left() + 84.0, r.center().y - 12.0), vec2(r.width() - 84.0 - 120.0, 24.0));
        let shape_name = FADE_SHAPES.get(fade.shape as usize).copied().unwrap_or("custom");
        if text_pill(ui, shape, shape_name, theme::regular(11.0), BG, TEXT_DIM)
            .on_hover_text("Click for the next shape")
            .clicked()
        {
            let next = (fade.shape + 1) % 7;
            app.edit("Fade shape", |p| {
                if let Some(it) = p.tracks.iter_mut().find_map(|t| t.item_mut(id)) {
                    if fade_out { it.fade_out.shape = next } else { it.fade_in.shape = next }
                }
            });
        }
    }

    let rate = item.take().map_or(1.0, |t| t.playrate);
    let (dx, resp) =
        drag_row(ui, &painter, row(), "Play rate", &format!("{rate:.3}×"), "Drag to change, double-click for 1×");
    if dx != 0.0 {
        let new = (rate * (1.0 + dx as f64 * 0.002)).clamp(0.1, 10.0);
        edit_item(app, "Play rate", &|it| {
            let active = it.active_take;
            if let Some(t) = it.takes.get_mut(active) {
                t.playrate = new;
            }
        });
    }
    if resp.double_clicked() {
        edit_item(app, "Play rate", &|it| {
            let active = it.active_take;
            if let Some(t) = it.takes.get_mut(active) {
                t.playrate = 1.0;
            }
        });
    }
    if resp.drag_stopped() || resp.double_clicked() {
        app.end_gesture();
    }

    let edit_take = |app: &mut ScytheApp, label: &str, f: &dyn Fn(&mut scythe_core::Take)| {
        edit_item(app, label, &|it| {
            let active = it.active_take;
            if let Some(t) = it.takes.get_mut(active) {
                f(t);
            }
        });
    };
    let pitch = item.take().map_or(0.0, |t| t.pitch);
    let (dx, resp) = drag_row(
        ui,
        &painter,
        row(),
        "Pitch",
        &format!("{pitch:+.2} st"),
        "Drag to shift in semitones, double-click for none",
    );
    if dx != 0.0 {
        let new = (pitch + dx as f64 * 0.02).clamp(-24.0, 24.0);
        edit_take(app, "Pitch", &|t| t.pitch = new);
    }
    if resp.double_clicked() {
        edit_take(app, "Pitch", &|t| t.pitch = 0.0);
    }
    if resp.drag_stopped() || resp.double_clicked() {
        app.end_gesture();
    }

    let mode = item.take().map_or(ChannelMode::Normal, |t| t.channel_mode);
    let resp = menu_row(ui, &painter, row(), "Channels", &mode.label(), "Which source channels play");
    let mut chosen = None;
    egui::Popup::menu(&resp).show(|ui| {
        let mut choose = |ui: &mut Ui, m: ChannelMode| {
            if ui.selectable_label(mode == m, m.label()).clicked() {
                chosen = Some(m);
            }
        };
        for m in [ChannelMode::Normal, ChannelMode::ReverseStereo, ChannelMode::Downmix] {
            choose(ui, m);
        }
        for c in 0..2 {
            choose(ui, ChannelMode::Mono(c));
        }
        ui.menu_button("Mono", |ui| (0..16).for_each(|c| choose(ui, ChannelMode::Mono(c))));
        ui.menu_button("Stereo", |ui| (0..15).for_each(|c| choose(ui, ChannelMode::Stereo(c))));
    });
    if let Some(m) = chosen {
        app.edit("Take channel mode", |p| {
            if let Some(t) = p.tracks.iter_mut().find_map(|t| t.item_mut(id)).and_then(|it| {
                let active = it.active_take;
                it.takes.get_mut(active)
            }) {
                t.channel_mode = m;
            }
        });
    }

    let base = item.timebase.map_or("Project default", Timebase::label);
    let resp = menu_row(ui, &painter, row(), "Timebase", base, "What the item follows when the tempo changes");
    let mut chosen = None;
    egui::Popup::menu(&resp).show(|ui| {
        if ui.selectable_label(item.timebase.is_none(), "Project default").clicked() {
            chosen = Some(None);
        }
        for tb in Timebase::ALL {
            if ui.selectable_label(item.timebase == Some(tb), tb.label()).clicked() {
                chosen = Some(Some(tb));
            }
        }
    });
    if let Some(tb) = chosen {
        app.edit("Item timebase", |p| {
            if let Some(it) = p.tracks.iter_mut().find_map(|t| t.item_mut(id)) {
                it.timebase = tb;
            }
        });
    }

    let preserve = item.take().is_none_or(|t| t.preserve_pitch);
    for (label, on, toggle) in [("Keep pitch", preserve, 2), ("Loop source", item.looped, 0), ("Mute", item.muted, 1)] {
        let r = row();
        painter.rect_filled(r, CornerRadius::same(12), RAISED);
        painter.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, label, theme::regular(13.0), TEXT);
        let sw = Rect::from_min_size(pos2(r.right() - 12.0 - 36.0, r.center().y - 11.0), vec2(36.0, 22.0));
        if switch(ui, sw, on, ACCENT).clicked() {
            app.edit(label, |p| {
                if let Some(it) = p.tracks.iter_mut().find_map(|t| t.item_mut(id)) {
                    match toggle {
                        0 => it.looped = !it.looped,
                        1 => it.muted = !it.muted,
                        _ => {
                            let active = it.active_take;
                            if let Some(t) = it.takes.get_mut(active) {
                                t.preserve_pitch = !t.preserve_pitch;
                            }
                        }
                    }
                }
            });
        }
    }

    // The active take's own effects, which play before the track's.
    let owner = FxOwner::Take(id, item.active_take);
    for (k, slot) in item.take().map(|t| t.fx()).unwrap_or_default().iter().enumerate() {
        let r = row();
        painter.rect_filled(r, CornerRadius::same(12), RAISED);
        let edit = crate::ui::fx_editor::kind_at(app, &owner, slot, &[k]).is_some();
        let (short, _) = split_plugin_name(&slot.name);
        let text = format!("Take FX · {short}");
        let text = widgets::truncate(ui, &text, &theme::regular(13.0), r.width() - if edit { 130.0 } else { 76.0 });
        let color = if slot.enabled { TEXT } else { TEXT_DIM };
        painter.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, text, theme::regular(13.0), color);
        editor_pill(app, ui, r, &owner, &[k], edit);
        let sw = Rect::from_min_size(pos2(r.right() - 44.0, r.center().y - 9.0), vec2(30.0, 18.0));
        if switch(ui, sw, slot.enabled, ACCENT).on_hover_text("Bypass").clicked() {
            crate::ui::fx_editor::edit_slot(app, &owner, &[k], "Toggle FX bypass", &|s| s.enabled = !s.enabled);
        }
    }
}

/// A rig's stages in one line: the amp's model and the cab, and what is switched off.
fn rig_summary(s: &scythe_engine::rig::RigSettings) -> String {
    let stem = |p: &str| {
        std::path::Path::new(p).file_stem().map_or_else(|| p.to_owned(), |s| s.to_string_lossy().into_owned())
    };
    let mut parts = vec![s.amp.model.as_deref().map_or_else(|| "no model".to_owned(), stem)];
    match (&s.cab.ir, s.cab.enabled) {
        (Some(ir), true) => parts.push(format!("cab {}", stem(ir))),
        (_, false) => parts.push("cab off".into()),
        (None, true) => parts.push("no IR".into()),
    }
    for (on, name) in [(s.gate.enabled, "gate"), (s.eq.enabled, "EQ")] {
        parts.push(format!("{name} {}", if on { "on" } else { "off" }));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_names_split_on_type_prefix() {
        assert_eq!(split_plugin_name("VST3: Curve 3 (AcmeAudio)"), ("Curve 3 (AcmeAudio)".into(), "VST3".into()));
        assert_eq!(split_plugin_name("EQ"), ("EQ".into(), "plugin".into()));
    }

    #[test]
    fn parameter_views_find_effects_inside_containers() {
        let [a, b, first] = [0, 1, 2].map(|i| scythe_engine::builtin::Builtin::ALL[i].slot());
        let mut c = FxSlot::container();
        c.set_container_children(&[a, b.clone()]);
        let chain = [first.clone(), c];
        assert_eq!(slot_at(&chain, &[0]).unwrap().name, first.name);
        assert_eq!(slot_at(&chain, &[1, 1]).unwrap().name, b.name);
        assert!(slot_at(&chain, &[1, 2]).is_none() && slot_at(&chain, &[]).is_none());
    }
}

/// Sets the record input of `track` and, as REAPER does with a selection, of the other selected
/// tracks.
fn set_rec_input(app: &mut ScytheApp, track: TrackId, input: i64) {
    let peers = app.selection_peers(track);
    app.edit("Set record input", |p| {
        if let Some(t) = p.track_mut(track) {
            t.rec_input = input;
        }
        for &k in &peers {
            p.tracks[k].rec_input = input;
        }
    });
}

/// A selected track's send level following another's from `before` to `after`: by the same
/// change in dB, as selection-grouped faders move; silence stays below -150 dB.
fn follow_gain(level: f64, before: f64, after: f64) -> f64 {
    use scythe_core::units::{db_to_gain, gain_to_db};
    if after <= 0.0 {
        return 0.0;
    }
    let delta = gain_to_db(after) - gain_to_db(before.max(1e-8));
    let db = gain_to_db(level.max(1e-8)) + delta;
    if db <= -150.0 { 0.0 } else { db_to_gain(db.min(12.0)) }
}

#[cfg(test)]
mod selection_tests {
    use super::follow_gain;

    #[test]
    fn grouped_send_levels_move_by_the_same_db() {
        let half = scythe_core::units::db_to_gain(-6.0);
        let got = follow_gain(half, 1.0, scythe_core::units::db_to_gain(3.0));
        assert!((scythe_core::units::gain_to_db(got) + 3.0).abs() < 1e-9);
        assert_eq!(follow_gain(half, 1.0, 0.0), 0.0);
    }
}
