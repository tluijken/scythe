//! ReaTune: a tuner reading the detected note, its cents and frequency, over the automatic
//! correction's settings (reference, scale, attack, window and pitch shifter).

use std::time::{Duration, Instant};

use egui::{Align2, CornerRadius, Rect, Stroke, Ui, pos2, vec2};
use scythe_engine::stock::reatune::{Tune, TuneSettings};

use super::network::toggle;
use super::{Ctx, Field, card, field_box, section_title, split_top};
use crate::theme::{self, ACCENT, BG, TEXT, TEXT_DIM, TEXT_MID};
use crate::ui::widgets;

/// The scale's notes from A, bit `k` the note `k` semitones above A.
const NOTES: [&str; 12] = ["A", "A#", "B", "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#"];
const ALL: u32 = 0xfff;

/// REAPER's pitch shifters by the high 16 bits of a pitch mode.
pub(super) const SHIFTERS: [(u32, &str); 11] = [
    (0, "SoundTouch"),
    (2, "Simple windowed"),
    (6, "élastique 2.2.8 Pro"),
    (7, "élastique 2.2.8 Efficient"),
    (8, "élastique 2.2.8 Soloist"),
    (9, "élastique 3.3.3 Pro"),
    (10, "élastique 3.3.3 Efficient"),
    (11, "élastique 3.3.3 Soloist"),
    (13, "Rubber Band Library"),
    (14, "Rrreeeaaa"),
    (15, "ReaReaRea"),
];

/// How long the display keeps the last note once the pitch is gone.
const HOLD: Duration = Duration::from_millis(600);

pub(super) fn shifter_name(mode: u32) -> String {
    SHIFTERS.iter().find(|s| s.0 == mode >> 16).map_or_else(|| format!("Mode {}", mode >> 16), |s| s.1.to_owned())
}

/// The shifter `engine` as a pitch mode: the sub-mode is kept while the shifter stays.
pub(super) fn with_shifter(mode: u32, engine: u32) -> u32 {
    if mode >> 16 == engine { mode } else { engine << 16 }
}

fn set(cx: &mut Ctx, next: TuneSettings, once: bool) {
    if once {
        cx.edit_once("Adjust ScyTune", |t: &mut Tune| t.set_settings(next));
    } else {
        cx.edit("Adjust ScyTune", |t: &mut Tune| t.set_settings(next));
    }
}

pub fn show(cx: &mut Ctx, ui: &mut Ui, rect: Rect) {
    let Some((s, detected)) = cx.read(|t: &mut Tune| (t.settings(), t.detected())) else { return };
    let now = Instant::now();
    match detected {
        Some(d) => cx.ed.tuner = Some((d, now)),
        None if cx.ed.tuner.as_ref().is_some_and(|(_, at)| now - *at > HOLD) => cx.ed.tuner = None,
        None => {}
    }
    let (display, controls) = split_top(rect, (rect.height() * 0.42).clamp(130.0, 220.0), 8.0);
    card(ui, display);
    tuner(cx, ui, display);
    card(ui, controls);
    section_title(ui, controls, "Correction");
    let inner = Rect::from_min_max(controls.min + vec2(12.0, 36.0), controls.max - vec2(12.0, 10.0));
    let row =
        |k: usize| Rect::from_min_size(pos2(inner.left(), inner.top() + k as f32 * 38.0), vec2(inner.width(), 28.0));
    let r = row(0);
    let sw = Rect::from_min_size(r.min, vec2(200.0, r.height()));
    if toggle(ui, sw, s.correct, "Automatic correction") {
        set(cx, TuneSettings { correct: !s.correct, ..s }, true);
    }
    let pill = Rect::from_min_max(pos2((r.right() - 220.0).max(sw.right() + 8.0), r.top()), r.max);
    ui.painter().text(
        pill.left_center() - vec2(8.0, 0.0),
        Align2::RIGHT_CENTER,
        "Shifter",
        theme::regular(12.0),
        TEXT_MID,
    );
    let resp = widgets::text_pill(ui, pill, &shifter_name(s.shifter), theme::regular(12.0), theme::RAISED_HI, TEXT)
        .on_hover_text("The pitch shifter correction runs through");
    egui::Popup::menu(&resp).show(|ui| {
        for (engine, name) in SHIFTERS {
            if ui.selectable_label(s.shifter >> 16 == engine, name).clicked() {
                set(cx, TuneSettings { shifter: with_shifter(s.shifter, engine), ..s }, true);
            }
        }
    });

    let r = row(1);
    let w = (r.width() - 16.0) / 3.0;
    let fields = [
        (1, "Reference A4", s.reference as f64, 400.0, 480.0, format!("{} Hz", s.reference)),
        (2, "Attack", s.attack_ms as f64, 0.0, 1000.0, format!("{} ms", s.attack_ms)),
        (3, "Window", s.window_ms as f64, 10.0, 500.0, format!("{} ms", s.window_ms)),
    ];
    for (k, (key, label, value, min, max, text)) in fields.into_iter().enumerate() {
        let fr = Rect::from_min_size(pos2(r.left() + k as f32 * (w + 8.0), r.top()), vec2(w, r.height()));
        let f = Field { key, value, min, max, log: false, text };
        let change = field_box(cx, ui, fr, &f, label);
        if let Some(v) = change.value {
            let v = v.round() as u32;
            let next = match key {
                1 => TuneSettings { reference: v, ..s },
                2 => TuneSettings { attack_ms: v, ..s },
                _ => TuneSettings { window_ms: v, ..s },
            };
            set(cx, next, false);
        }
        if change.done {
            cx.end();
        }
    }

    let r = row(2);
    let label = pos2(r.left(), (r.bottom() + 10.0).min(inner.bottom()) / 2.0 + r.top() / 2.0);
    ui.painter().text(label, Align2::LEFT_CENTER, "Scale", theme::regular(12.0), TEXT_MID);
    let all = Rect::from_min_size(pos2(r.right() - 52.0, r.top()), vec2(52.0, r.height()));
    if widgets::text_pill(ui, all, "All", theme::regular(11.0), theme::RAISED_HI, TEXT)
        .on_hover_text("Allow every note")
        .clicked()
    {
        set(cx, TuneSettings { scale: ALL, ..s }, true);
    }
    let keys = Rect::from_min_max(
        pos2(r.left() + 52.0, r.top()),
        pos2(all.left() - 8.0, (r.bottom() + 10.0).min(inner.bottom())),
    );
    let kw = keys.width() / 12.0;
    for (k, name) in NOTES.iter().enumerate() {
        let kr =
            Rect::from_min_size(pos2(keys.left() + k as f32 * kw + 1.0, keys.top()), vec2(kw - 2.0, keys.height()));
        let on = s.scale & (1 << k) != 0;
        let resp = ui
            .interact(kr, egui::Id::unique(("fx-tune-key", &cx.ed.owner, &cx.ed.path, k)), egui::Sense::click())
            .on_hover_text("Click to let correction land on the note or not");
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, format!("Note {name}")));
        if resp.clicked() {
            set(cx, TuneSettings { scale: s.scale ^ (1 << k), ..s }, true);
        }
        let fill = if on {
            theme::with_alpha(ACCENT, 110)
        } else if name.contains('#') {
            BG
        } else {
            theme::RAISED_HI
        };
        ui.painter().rect_filled(kr, CornerRadius::same(6), fill);
        ui.painter().text(
            kr.center(),
            Align2::CENTER_CENTER,
            *name,
            theme::regular(10.0),
            if on { TEXT } else { TEXT_MID },
        );
    }
    if s.scale & ALL == 0 {
        let note = Rect::from_min_size(pos2(inner.left(), keys.bottom() + 6.0), vec2(inner.width(), 16.0));
        ui.painter().text(
            note.left_center(),
            Align2::LEFT_CENTER,
            "No note allowed: correction leaves the pitch alone",
            theme::regular(11.0),
            theme::YELLOW,
        );
    }
}

/// The note, how far off it is in cents on a needle, and its frequency.
fn tuner(cx: &Ctx, ui: &Ui, rect: Rect) {
    let reading = cx.ed.tuner.as_ref().map(|(d, _)| d);
    let painter = ui.painter();
    let centre = pos2(rect.center().x, rect.top() + rect.height() * 0.36);
    let (name, color) = match reading {
        Some(d) => (d.name.clone(), cents_color(d.cents)),
        None => ("–".to_owned(), TEXT_DIM),
    };
    painter.text(centre, Align2::CENTER_CENTER, name, theme::semibold((rect.height() * 0.28).clamp(26.0, 54.0)), color);
    let detail = match reading {
        Some(d) => format!("{:+.0} cents · {:.1} Hz", d.cents, d.hz),
        None => "No pitch".to_owned(),
    };
    let (left, right) = (centre - vec2(rect.width() * 0.3, 0.0), centre + vec2(rect.width() * 0.3, 0.0));
    painter.text(left, Align2::CENTER_CENTER, "flat", theme::regular(12.0), TEXT_DIM);
    painter.text(right, Align2::CENTER_CENTER, "sharp", theme::regular(12.0), TEXT_DIM);
    let scale = Rect::from_min_max(
        pos2(rect.left() + 24.0, rect.bottom() - 46.0),
        pos2(rect.right() - 24.0, rect.bottom() - 30.0),
    );
    painter.rect_filled(scale, CornerRadius::same(4), BG);
    let x = |c: f64| scale.left() + scale.width() * ((c + 50.0) / 100.0).clamp(0.0, 1.0) as f32;
    let zone = Rect::from_min_max(pos2(x(-5.0), scale.top()), pos2(x(5.0), scale.bottom()));
    painter.rect_filled(zone, CornerRadius::same(2), theme::with_alpha(theme::GREEN, 50));
    for c in [-50.0, -25.0, 0.0, 25.0, 50.0] {
        let tick = x(c);
        painter.line_segment([pos2(tick, scale.top()), pos2(tick, scale.bottom())], Stroke::new(1.0, theme::RAISED_HI));
        painter.text(
            pos2(tick, scale.bottom() + 8.0),
            Align2::CENTER_CENTER,
            format!("{c:+.0}"),
            theme::regular(10.0),
            TEXT_DIM,
        );
    }
    if let Some(d) = reading {
        let at = x(d.cents);
        painter.line_segment(
            [pos2(at, scale.top() - 6.0), pos2(at, scale.bottom() + 2.0)],
            Stroke::new(3.0, cents_color(d.cents)),
        );
    }
    painter.text(
        pos2(rect.center().x, scale.top() - 16.0),
        Align2::CENTER_CENTER,
        detail,
        theme::mono(12.0),
        if reading.is_some() { TEXT } else { TEXT_DIM },
    );
}

fn cents_color(cents: f64) -> egui::Color32 {
    match cents.abs() {
        c if c < 5.0 => theme::GREEN,
        c if c < 15.0 => theme::YELLOW,
        _ => theme::PINK,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scythe_engine::builtin::stock_slot;
    use scythe_engine::stock::reatune::DEFAULTS;

    use crate::ui::fx_editor::Kind;
    use crate::ui::fx_editor::network::tests::{app_with, saved, with_cx};

    #[test]
    fn edits_are_saved_in_reapers_state_and_undo() {
        let fresh: Vec<u8> = DEFAULTS.iter().flat_map(|w| w.to_le_bytes()).collect();
        let stock = scythe_engine::stock::by_name("ReaTune").unwrap();
        let (mut app, mut ed) = app_with(stock_slot(stock, &fresh), Kind::Tune);
        with_cx(&mut app, &mut ed, |cx| {
            let s = cx.read(|t: &mut Tune| t.settings()).unwrap();
            set(cx, TuneSettings { correct: true, ..s }, true);
            set(cx, TuneSettings { correct: true, reference: 442, ..s }, false);
            set(cx, TuneSettings { correct: true, reference: 443, ..s }, false);
            cx.end();
            let s = cx.read(|t: &mut Tune| t.settings()).unwrap();
            set(cx, TuneSettings { scale: s.scale ^ 1, shifter: with_shifter(s.shifter, 2), ..s }, true);
        });
        let state = saved(&app);
        assert_eq!(state.len(), fresh.len());
        let words: Vec<u32> = state.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
        assert_eq!((words[4], words[3], words[5], words[18]), (1, 443, 0xffe, 2 << 16));
        assert_eq!(TuneSettings::parse(&state).reference, 443);
        app.undo();
        assert_eq!(TuneSettings::parse(&saved(&app)).reference, 443);
        assert_eq!(TuneSettings::parse(&saved(&app)).scale, 0xfff);
        app.undo();
        assert_eq!(TuneSettings::parse(&saved(&app)).reference, 440, "a drag is one undo step");
        app.undo();
        assert_eq!(saved(&app), fresh);
        let running = with_cx(&mut app, &mut ed, |cx| cx.read(|t: &mut Tune| t.settings())).unwrap();
        assert_eq!(running, TuneSettings::parse(&fresh), "undo reaches the running effect");
    }

    #[test]
    fn shifters_keep_their_sub_mode() {
        assert_eq!(shifter_name(0xb_0000), "élastique 3.3.3 Soloist");
        assert_eq!(shifter_name(12 << 16), "Mode 12");
        assert_eq!(with_shifter((2 << 16) | 3, 2), (2 << 16) | 3);
        assert_eq!(with_shifter((2 << 16) | 3, 9), 9 << 16);
        assert_eq!(cents_color(-3.0), theme::GREEN);
        assert_eq!(cents_color(30.0), theme::PINK);
    }
}
