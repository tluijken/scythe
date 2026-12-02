//! ReaSamplOmatic5000: the sample it plays, chosen from a file dialog, over the notes that play
//! it.

use egui::{Align2, Pos2, Rect, Stroke, Ui, pos2, vec2};
use scythe_chooser::Shown;
use scythe_engine::sampler::Rs5kCompat;

use super::{Ctx, area, card, polyline, section_title, split_top};
use crate::theme::{self, ACCENT, BG, TEXT, TEXT_DIM, TEXT_MID};
use crate::ui::widgets;

const CHOOSE: &str = "Choose sample…";
const NONE: &str = "No sample loaded";

fn note_name(key: u8) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[key as usize % 12], key as i32 / 12 - 1)
}

pub fn show(cx: &mut Ctx, ui: &mut Ui, rect: Rect) {
    let bins = (rect.width() as usize / 3).max(1);
    let Some((settings, peaks)) = cx.read(|s: &mut Rs5kCompat| (s.settings().clone(), s.overview(bins))) else {
        return;
    };
    let (wave, bottom) = split_top(rect, rect.height() - 96.0, 8.0);
    card(ui, wave);
    let name = std::path::Path::new(&settings.file)
        .file_name()
        .map_or_else(|| NONE.to_owned(), |n| n.to_string_lossy().into_owned());
    section_title(ui, wave, "Sample");
    let plot = Rect::from_min_max(wave.min + vec2(10.0, 30.0), wave.max - vec2(10.0, 10.0));
    if peaks.is_empty() {
        let text = if settings.file.is_empty() { NONE } else { "The sample is empty" };
        ui.painter().text(plot.center(), Align2::CENTER_CENTER, text, theme::regular(12.0), TEXT_DIM);
    } else {
        let top = peaks.iter().copied().fold(1e-6f32, f32::max);
        let x = |i: usize| plot.left() + plot.width() * i as f32 / (peaks.len() - 1).max(1) as f32;
        let y = |v: f32| plot.center().y - plot.height() / 2.0 * v / top;
        let upper: Vec<Pos2> = peaks.iter().enumerate().map(|(i, v)| pos2(x(i), y(*v))).collect();
        let lower: Vec<Pos2> = peaks.iter().enumerate().map(|(i, v)| pos2(x(i), y(-*v))).collect();
        area(ui, plot, &upper, plot.center().y, theme::with_alpha(ACCENT, 60));
        area(ui, plot, &lower, plot.center().y, theme::with_alpha(ACCENT, 60));
        polyline(ui, plot, upper, Stroke::new(1.5, TEXT));
        polyline(ui, plot, lower, Stroke::new(1.5, TEXT));
    }

    card(ui, bottom);
    let inner = bottom.shrink2(vec2(12.0, 10.0));
    let button = Rect::from_min_size(inner.min, vec2(130.0, 26.0));
    if widgets::text_pill(ui, button, CHOOSE, theme::semibold(12.0), ACCENT, BG).clicked() {
        choose(cx);
    }
    let label = Rect::from_min_max(pos2(button.right() + 12.0, button.top()), pos2(inner.right(), button.bottom()));
    let resp = ui.allocate_rect(label, egui::Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &name));
    let shown = widgets::truncate(ui, &name, &theme::regular(12.0), label.width());
    if !settings.file.is_empty() {
        resp.on_hover_text(&settings.file);
    }
    let color = if settings.file.is_empty() { TEXT_DIM } else { TEXT };
    ui.painter().text(label.left_center(), Align2::LEFT_CENTER, shown, theme::regular(12.0), color);

    let row = Rect::from_min_size(pos2(inner.left(), button.bottom() + 10.0), vec2(inner.width(), 22.0));
    match &cx.ed.notice {
        Some(notice) => {
            let resp = ui.allocate_rect(row, egui::Sense::hover());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, notice));
            let shown = widgets::truncate(ui, notice, &theme::regular(12.0), row.width());
            ui.painter().text(row.left_center(), Align2::LEFT_CENTER, shown, theme::regular(12.0), theme::PINK);
        }
        None => {
            let notes = if settings.note_lo == settings.note_hi {
                note_name(settings.note_lo)
            } else {
                format!("{} to {}", note_name(settings.note_lo), note_name(settings.note_hi))
            };
            let channel =
                if settings.channel == 0 { "any channel".to_owned() } else { format!("channel {}", settings.channel) };
            let text = format!("Plays notes {notes} on {channel} · {} voices", settings.max_voices);
            ui.painter().text(row.left_center(), Align2::LEFT_CENTER, text, theme::regular(12.0), TEXT_MID);
        }
    }
}

/// Asks for a sample file and loads it into the running sampler as one undo step; the file is
/// decoded before the effect is touched, so it plays on meanwhile.
fn choose(cx: &mut Ctx) {
    let dialog = rfd::FileDialog::new().add_filter("Audio", scythe_decode::REFERENCE_EXTENSIONS);
    let picked = match crate::file_dialog::show(|| dialog.pick_file()) {
        Shown::Picked(p) => p,
        Shown::Cancelled => return,
        Shown::NoDialog => {
            cx.ed.notice = Some(scythe_chooser::NO_DIALOG.to_owned());
            return;
        }
    };
    cx.ed.notice = load(cx, &picked).err();
}

/// Loads `file` into the sampler, stored as REAPER stores it (absolute).
fn load(cx: &mut Ctx, file: &std::path::Path) -> Result<(), String> {
    let Some(loader) = cx.read(|s: &mut Rs5kCompat| s.loader()) else { return Err("not a sampler".into()) };
    let stored = loader.stored_path(file).to_string_lossy().into_owned();
    let sample = loader.load(&stored)?;
    cx.edit_once("Load sample", |s: &mut Rs5kCompat| s.set_sample(&stored, sample));
    Ok(())
}
