//! The network effects' editors: ScyStream's mode, identifier and destination, ScyNINJAM's
//! login, session and remote channels, ScyCast's server and encoder. A text setting is taken
//! when Enter is pressed or its field loses focus, as an undo step of its own; Escape gives the
//! typing up.

use std::time::{Duration, Instant};

use egui::{Align2, Color32, CornerRadius, Rect, Sense, Ui, pos2, vec2};
use scythe_engine::stock::ninjam::{Login, RemoteChannel, Status as NinjamStatus, channel_key};
use scythe_engine::stock::reacast::{self, BITRATES, Cast, RATES, Status as CastStatus};
use scythe_engine::stock::reaninjam::{self, ChannelMix, Ninjam};
use scythe_engine::stock::reastream::{self, Stream};

use super::model::amp_db;
use super::{Ctx, Field, card, field_box, knob_row, section_title, split_left, split_top, switch_param, value_box};
use crate::ninjam_login::Saved;
use crate::theme::{self, ACCENT, BG, TEXT, TEXT_DIM, TEXT_MID};
use crate::ui::widgets;

const LABEL_W: f32 = 104.0;
const ROW: f32 = 28.0;
const STEP: f32 = 36.0;

/// Keys of the text fields, for their drafts.
const IDENTIFIER: u64 = 1;
const DESTINATION: u64 = 2;
const NINJAM_HOST: u64 = 10;
const NINJAM_USER: u64 = 11;
const NINJAM_PASSWORD: u64 = 12;
const CAST_HOST: u64 = 20;
const CAST_PORT: u64 = 21;
const CAST_PASSWORD: u64 = 22;
const CAST_NAME: u64 = 23;
const CAST_GENRE: u64 = 24;
const CAST_URL: u64 = 25;
const CAST_TITLE: u64 = 26;
/// Tells a remote channel's pan field from its volume field, both keyed by the channel.
const PAN_KEY: u64 = 1 << 63;

/// `s` cut to at most `max` bytes on a character boundary, as REAPER's fixed-size strings
/// hold it.
pub(super) fn fit(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// A labelled one-line text field showing `current`. Returns the text once it is taken and
/// differs from `current`.
#[allow(clippy::too_many_arguments)]
pub(super) fn text_row(
    cx: &mut Ctx,
    ui: &mut Ui,
    rect: Rect,
    key: u64,
    label: &str,
    current: &str,
    secret: bool,
    max: usize,
) -> Option<String> {
    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, label, theme::regular(12.0), TEXT_MID);
    let (_, mut field) = split_left(rect, LABEL_W, 0.0);
    if secret {
        let (f, eye) = split_left(field, field.width() - 58.0, 6.0);
        field = f;
        let shown = cx.ed.reveal;
        let tip = if shown { "Hide the password" } else { "Show the password" };
        if widgets::text_pill(
            ui,
            eye,
            if shown { "Hide" } else { "Show" },
            theme::regular(11.0),
            theme::RAISED_HI,
            TEXT,
        )
        .on_hover_text(tip)
        .clicked()
        {
            cx.ed.reveal = !shown;
        }
    }
    let mut text = cx.ed.drafts.get(&key).cloned().unwrap_or_else(|| current.to_owned());
    let edit = egui::TextEdit::singleline(&mut text)
        .id(egui::Id::unique(("fx-ed-text", &cx.ed.owner, &cx.ed.path, key)))
        .hint_text(label)
        .password(secret && !cx.ed.reveal)
        .font(theme::regular(12.0))
        .margin(vec2(8.0, 5.0))
        .align(Align2::LEFT_CENTER)
        .char_limit(max);
    let resp = ui.put(field, edit);
    if resp.has_focus() {
        cx.ed.drafts.insert(key, text.clone());
    }
    if resp.lost_focus() && cx.ed.drafts.remove(&key).is_some() {
        let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let text = fit(&text, max);
        if !escape && text != current {
            return Some(text);
        }
    }
    None
}

/// A labelled pill that opens a menu of `options`; returns the one picked.
fn choice(
    ui: &mut Ui,
    rect: Rect,
    label: &str,
    shown: &str,
    options: &[String],
    current: Option<usize>,
) -> Option<usize> {
    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, label, theme::regular(12.0), TEXT_MID);
    let (_, pill) = split_left(rect, LABEL_W, 0.0);
    let pill = Rect::from_min_size(pill.min, vec2(pill.width().min(200.0), pill.height()));
    let resp = widgets::text_pill(ui, pill, shown, theme::regular(12.0), theme::RAISED_HI, TEXT);
    let mut picked = None;
    egui::Popup::menu(&resp).show(|ui| {
        for (i, o) in options.iter().enumerate() {
            if ui.selectable_label(current == Some(i), o).clicked() {
                picked = Some(i);
            }
        }
    });
    picked
}

/// A dot in `color` and a line of text.
fn status_line(ui: &mut Ui, rect: Rect, color: Color32, text: &str) {
    let resp = ui.allocate_rect(rect, Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
    let dot = pos2(rect.left() + 6.0, rect.center().y);
    ui.painter().circle_filled(dot, 5.0, color);
    let shown = widgets::truncate(ui, text, &theme::regular(12.0), rect.width() - 20.0);
    if shown != text {
        resp.on_hover_text(text);
    }
    ui.painter().text(dot + vec2(12.0, 0.0), Align2::LEFT_CENTER, shown, theme::regular(12.0), TEXT);
}

/// A switch with a label that is not a parameter; returns whether it was clicked.
pub(super) fn toggle(ui: &mut Ui, rect: Rect, on: bool, label: &str) -> bool {
    let resp = ui.allocate_rect(rect, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, label));
    let sw = Rect::from_min_size(pos2(rect.left(), rect.center().y - 10.0), vec2(34.0, 20.0));
    let painter = ui.painter();
    painter.rect_filled(sw, CornerRadius::same(255), if on { ACCENT } else { theme::SWITCH_OFF });
    let knob_x = if on { sw.right() - 10.0 } else { sw.left() + 10.0 };
    painter.circle_filled(pos2(knob_x, sw.center().y), 7.0, TEXT);
    painter.text(pos2(sw.right() + 8.0, rect.center().y), Align2::LEFT_CENTER, label, theme::regular(12.0), TEXT_MID);
    resp.clicked()
}

fn rows(rect: Rect) -> impl Fn(usize) -> Rect {
    move |k| Rect::from_min_size(pos2(rect.left(), rect.top() + k as f32 * STEP), vec2(rect.width(), ROW))
}

fn inner(card: Rect) -> Rect {
    Rect::from_min_max(card.min + vec2(12.0, 36.0), card.max - vec2(12.0, 10.0))
}

/// ScyStream's settings changed by `f`, as one undo step.
pub(super) fn set_stream(cx: &mut Ctx, label: &str, f: impl FnOnce(&mut reastream::Settings)) {
    cx.edit_once(label, |st: &mut Stream| {
        let mut s = st.settings().clone();
        f(&mut s);
        st.set_settings(s);
    });
}

pub fn stream(cx: &mut Ctx, ui: &mut Ui, rect: Rect) {
    let Some((s, received, linked, dropped)) =
        cx.read(|st: &mut Stream| (st.settings().clone(), st.received(), st.linked(), st.dropped()))
    else {
        return;
    };
    let (top, bottom) = split_top(rect, rect.height() - 60.0, 8.0);
    card(ui, top);
    section_title(ui, top, "Stream");
    let row = rows(inner(top));
    let r = row(0);
    ui.painter().text(r.left_center(), Align2::LEFT_CENTER, "Mode", theme::regular(12.0), TEXT_MID);
    for (k, (label, send)) in [("Receive", false), ("Send", true)].into_iter().enumerate() {
        let pill = Rect::from_min_size(pos2(r.left() + LABEL_W + k as f32 * 92.0, r.top()), vec2(86.0, ROW));
        let on = s.send == send;
        let (bg, fg) = if on { (ACCENT, BG) } else { (theme::RAISED_HI, TEXT) };
        if widgets::text_pill(ui, pill, label, theme::semibold(12.0), bg, fg).clicked() && !on {
            cx.set_once(reastream::SEND, send as u8 as f64);
        }
    }
    let sw = Rect::from_min_max(pos2((r.left() + LABEL_W + 200.0).min(r.right() - 110.0), r.top()), r.max);
    switch_param(cx, ui, sw, reastream::ENABLED, "Enabled");
    if let Some(v) = text_row(cx, ui, row(1), IDENTIFIER, "Identifier", &s.identifier, false, 31) {
        set_stream(cx, "Set ScyStream identifier", |s| s.identifier = v);
    }
    if s.send {
        let (field, pill) = split_left(row(2), row(2).width() - 96.0, 8.0);
        if let Some(v) = text_row(cx, ui, field, DESTINATION, "Destination", &s.host, false, 127) {
            set_stream(cx, "Set ScyStream destination", |s| s.host = v);
        }
        if widgets::text_pill(ui, pill, "Broadcast", theme::regular(11.0), theme::RAISED_HI, TEXT)
            .on_hover_text("Send to the local network's broadcast address")
            .clicked()
        {
            set_stream(cx, "Set ScyStream destination", |s| s.host = "* broadcast".into());
        }
        let r = row(3);
        ui.painter().text(r.left_center(), Align2::LEFT_CENTER, "Channels", theme::regular(12.0), TEXT_MID);
        let field = Rect::from_min_size(pos2(r.left() + LABEL_W, r.top()), vec2(140.0, ROW));
        value_box(cx, ui, field, reastream::CHANNELS, "");
        let hint = "0 sends MIDI only";
        ui.painter().text(
            field.right_center() + vec2(10.0, 0.0),
            Align2::LEFT_CENTER,
            hint,
            theme::regular(11.0),
            TEXT_DIM,
        );
    } else {
        let r = row(2);
        let text = "Plays what a ScyStream or ReaStream sends with this identifier, added to the track";
        let text = widgets::truncate(ui, text, &theme::regular(11.0), r.width());
        ui.painter().text(r.left_center(), Align2::LEFT_CENTER, text, theme::regular(11.0), TEXT_DIM);
    }
    card(ui, bottom);
    let now = Instant::now();
    if let Some((frames, _)) = received
        && frames != cx.ed.heard.0
    {
        cx.ed.heard = (frames, Some(now));
    }
    let arriving = cx.ed.heard.1.is_some_and(|t| now - t < Duration::from_millis(500));
    let (color, text) = stream_status(&s, linked, received.map(|r| r.1), arriving, dropped);
    status_line(ui, bottom.shrink2(vec2(12.0, 0.0)), color, &text);
}

/// What a ScyStream is doing, for its status line.
pub(super) fn stream_status(
    s: &reastream::Settings,
    linked: bool,
    channels: Option<usize>,
    arriving: bool,
    dropped: u64,
) -> (Color32, String) {
    if !s.enabled {
        return (TEXT_DIM, "Off".into());
    }
    if !linked {
        return (TEXT_DIM, "Not on the network: only the live engine streams".into());
    }
    if s.send {
        let to = if s.host.trim().is_empty() || s.host.trim().starts_with('*') {
            "the local network (broadcast)".to_owned()
        } else {
            s.host.clone()
        };
        let what = if s.channels == 0 { "MIDI".to_owned() } else { format!("{} channels and MIDI", s.channels) };
        let lost = if dropped > 0 { format!(" · {dropped} blocks dropped") } else { String::new() };
        return (if dropped > 0 { theme::YELLOW } else { theme::GREEN }, format!("Sending {what} to {to}{lost}"));
    }
    match channels.filter(|_| arriving) {
        Some(n) => (theme::GREEN, format!("Receiving {n} channels")),
        None => {
            (theme::YELLOW, format!("Waiting for \u{201c}{}\u{201d} on UDP port {}", s.identifier, reastream::PORT))
        }
    }
}

/// The login a ScyNINJAM window starts from and whether it remembers the password: the
/// instance's last, else the last one kept in Scythe's settings, else an anonymous one.
fn fresh_login(last: Option<Login>, saved: Option<Saved>) -> (Login, bool) {
    let remember = saved.as_ref().is_some_and(|s| s.remember_password);
    match (last, saved) {
        (Some(last), _) => (last, remember),
        (None, Some(saved)) => (saved.login(), remember),
        (None, None) => (Login { anonymous: true, ..Default::default() }, false),
    }
}

/// Keeps the login just used as the last one, the password only when it is to be remembered.
fn remember_login(cx: &mut Ctx, login: &Login) {
    let saved = Saved::new(login, cx.ed.remember_password);
    if let Err(e) = cx.app.ninjam_login.save(&saved) {
        eprintln!("Cannot write {}: {e}", cx.app.ninjam_login.path().display());
    }
}

pub fn ninjam(cx: &mut Ctx, ui: &mut Ui, rect: Rect) {
    let Some((status, (bpm, bpi), (pos, len), session, last)) =
        cx.read(|n: &mut Ninjam| (n.status(), n.tempo(), n.interval(), n.session(), n.login().cloned()))
    else {
        return;
    };
    if cx.ed.login.is_none() {
        let (login, remember) = fresh_login(last, cx.app.ninjam_login.load());
        cx.ed.login = Some(Box::new(login));
        cx.ed.remember_password = remember;
    }
    let login = cx.ed.login.as_deref().cloned().unwrap_or_default();
    let (top, channels_rect) = split_top(rect, 6.0 * STEP + 40.0, 8.0);
    let (server, side) = split_left(top, (top.width() * 0.58).max(300.0), 8.0);
    card(ui, server);
    section_title(ui, server, "Server");
    let row = rows(inner(server));
    let mut next = login.clone();
    if let Some(v) = text_row(cx, ui, row(0), NINJAM_HOST, "Server", &login.host, false, 255) {
        next.host = v.trim().to_owned();
    }
    if let Some(v) = text_row(cx, ui, row(1), NINJAM_USER, "User name", &login.user, false, 63) {
        next.user = v.trim().to_owned();
    }
    if let Some(v) = text_row(cx, ui, row(2), NINJAM_PASSWORD, "Password", &login.password, true, 255) {
        next.password = v;
    }
    let (anonymous, remember) = split_left(row(3), row(3).width() * 0.5, 8.0);
    if toggle(ui, anonymous, login.anonymous, "Anonymous login") {
        next.anonymous = !login.anonymous;
    }
    if toggle(ui, remember, cx.ed.remember_password, "Remember password") {
        cx.ed.remember_password = !cx.ed.remember_password;
    }
    let busy = matches!(status, NinjamStatus::Connecting | NinjamStatus::Connected(_));
    let r = row(4);
    let button = Rect::from_min_size(r.min, vec2(110.0, ROW));
    let label = match status {
        NinjamStatus::Connecting => "Cancel",
        NinjamStatus::Connected(_) => "Disconnect",
        _ => "Connect",
    };
    let (bg, fg) = if busy { (theme::RAISED_HI, TEXT) } else { (ACCENT, BG) };
    let clicked = widgets::text_pill(ui, button, label, theme::semibold(12.0), bg, fg).clicked();
    let mut connect = clicked && !busy;
    if clicked && busy {
        cx.act(|n: &mut Ninjam| n.disconnect());
        cx.ed.notice = None;
    }
    if let NinjamStatus::License(text) = &status {
        let accept = Rect::from_min_size(pos2(button.right() + 8.0, r.top()), vec2(150.0, ROW));
        if widgets::text_pill(ui, accept, "Accept and connect", theme::semibold(12.0), theme::RAISED_HI, TEXT)
            .on_hover_text(text.as_str())
            .clicked()
        {
            next.agree = true;
            connect = true;
        }
    }
    if next.host.is_empty() && connect {
        cx.ed.notice = Some("Enter the server's address (host or host:port)".into());
        connect = false;
    }
    if connect {
        remember_login(cx, &next);
        let result = cx.act(|n: &mut Ninjam| n.connect(next.clone()));
        cx.ed.notice = result.and_then(Result::err);
    }
    cx.ed.login = Some(Box::new(next));
    let (color, text) = match (&cx.ed.notice, &status) {
        (Some(e), _) => (theme::PINK, e.clone()),
        (None, s) => ninjam_status(s, &login.host),
    };
    status_line(ui, row(5), color, &text);

    card(ui, side);
    section_title(ui, side, "Session");
    let si = inner(side);
    let tempo = if bpm > 0 { format!("{bpm} BPM · {bpi} beats per interval") } else { "No tempo yet".to_owned() };
    ui.painter().text(si.left_top() + vec2(0.0, 8.0), Align2::LEFT_CENTER, tempo, theme::regular(12.0), TEXT);
    let bar = Rect::from_min_size(si.left_top() + vec2(0.0, 22.0), vec2(si.width(), 8.0));
    ui.painter().rect_filled(bar, CornerRadius::same(4), BG);
    if len > 0 && bpi > 0 {
        let frac = (pos as f32 / len as f32).clamp(0.0, 1.0);
        let fill = Rect::from_min_size(bar.min, vec2(bar.width() * frac, bar.height()));
        ui.painter().rect_filled(fill, CornerRadius::same(4), ACCENT);
        for b in 1..bpi {
            let x = bar.left() + bar.width() * b as f32 / bpi as f32;
            ui.painter()
                .line_segment([pos2(x, bar.top()), pos2(x, bar.bottom())], egui::Stroke::new(1.0, theme::RAISED));
        }
        let beat = (pos * bpi as usize / len + 1).min(bpi as usize);
        ui.painter().text(
            bar.left_bottom() + vec2(0.0, 12.0),
            Align2::LEFT_CENTER,
            format!("Beat {beat} of {bpi}"),
            theme::regular(11.0),
            TEXT_DIM,
        );
    }
    let knobs = Rect::from_min_max(pos2(si.left(), bar.bottom() + 28.0), si.max);
    knob_row(cx, ui, knobs, &[(reaninjam::METRONOME, "Metronome"), (reaninjam::REMOTE, "Remote")]);

    card(ui, channels_rect);
    section_title(ui, channels_rect, "Remote channels");
    let list: Vec<RemoteChannel> = session.and_then(|s| s.channels.lock().ok().map(|c| c.clone())).unwrap_or_default();
    remote_channels(cx, ui, inner(channels_rect), &list, busy);
}

/// What a ScyNINJAM session is doing, for its status line.
pub(super) fn ninjam_status(status: &NinjamStatus, host: &str) -> (Color32, String) {
    match status {
        NinjamStatus::Closed => (TEXT_DIM, "Not connected".into()),
        NinjamStatus::Connecting => (theme::YELLOW, format!("Connecting to {host}…")),
        NinjamStatus::Connected(name) => (theme::GREEN, format!("Connected as {name}")),
        NinjamStatus::License(_) => (theme::YELLOW, "The server asks to accept its license first".into()),
        NinjamStatus::Failed(e) => (theme::PINK, e.clone()),
    }
}

/// A gain as the dB a volume field shows, -60 for silence.
fn gain_db(gain: f32) -> f64 {
    if gain <= 0.0 { -60.0 } else { (amp_db(gain) as f64).max(-60.0) }
}

fn db_gain(db: f64) -> f32 {
    if db <= -59.9 { 0.0 } else { 10f64.powf(db.min(12.0) / 20.0) as f32 }
}

/// An M pill, lit while muted; returns whether it was clicked.
fn mute_button(ui: &mut Ui, rect: Rect, muted: bool, label: &str) -> bool {
    let resp = ui.allocate_rect(rect, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, muted, label));
    let (bg, fg) = if muted { (theme::YELLOW, BG) } else { (BG, TEXT_MID) };
    let bg = if resp.hovered() && !muted { theme::RAISED_HI } else { bg };
    ui.painter().rect_filled(rect, CornerRadius::same(8), bg);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, "M", theme::semibold(11.0), fg);
    resp.on_hover_text(label).clicked()
}

fn remote_channels(cx: &mut Ctx, ui: &mut Ui, rect: Rect, list: &[RemoteChannel], connected: bool) {
    if list.is_empty() {
        let text = if connected { "No one else is playing yet" } else { "Connect to hear the other players" };
        ui.painter().text(rect.left_top() + vec2(0.0, 8.0), Align2::LEFT_CENTER, text, theme::regular(12.0), TEXT_DIM);
        return;
    }
    let mixes: Vec<ChannelMix> =
        cx.read(|n: &mut Ninjam| list.iter().map(|c| n.channel_mix(&c.user, c.index)).collect()).unwrap_or_default();
    let fits = ((rect.height() + 4.0) / 30.0).floor().max(1.0) as usize;
    let shown = if list.len() > fits { fits - 1 } else { list.len() };
    for (k, (c, mix)) in list.iter().zip(&mixes).take(shown).enumerate() {
        let r = Rect::from_min_size(pos2(rect.left(), rect.top() + k as f32 * 30.0), vec2(rect.width(), 26.0));
        let (name, controls) = split_left(r, r.width() - 304.0, 8.0);
        let (mute, controls) = split_left(controls, 28.0, 8.0);
        let (pan, volume) = split_left(controls, 92.0, 8.0);
        let user = c.user.split('@').next().unwrap_or(&c.user);
        let label = if c.name.is_empty() { user.to_owned() } else { format!("{user} · {}", c.name) };
        let shown = widgets::truncate(ui, &label, &theme::regular(12.0), name.width());
        let color = if c.active && !mix.mute { TEXT } else { TEXT_DIM };
        ui.painter().text(name.left_center(), Align2::LEFT_CENTER, shown, theme::regular(12.0), color);
        if mute_button(ui, mute, mix.mute, &format!("Mute {label}")) {
            cx.act(|n: &mut Ninjam| n.set_channel_mute(&c.user, c.index, !mix.mute));
        }
        let key = channel_key(&c.user, c.index);
        let percent = (mix.pan as f64 * 100.0).round();
        let text = scythe_core::units::format_pan(percent / 100.0);
        let f = Field { key: key ^ PAN_KEY, value: percent, min: -100.0, max: 100.0, log: false, text };
        if let Some(v) = field_box(cx, ui, pan, &f, "Pan").value {
            cx.act(|n: &mut Ninjam| n.set_channel_pan(&c.user, c.index, (v / 100.0) as f32));
        }
        let db = gain_db(mix.gain);
        let text = if mix.gain <= 0.0 { "-inf dB".to_owned() } else { format!("{db:+.1} dB") };
        let f = Field { key, value: db, min: -60.0, max: 12.0, log: false, text };
        if let Some(v) = field_box(cx, ui, volume, &f, "Volume").value {
            cx.act(|n: &mut Ninjam| n.set_channel_gain(&c.user, c.index, db_gain(v)));
        }
    }
    if shown < list.len() {
        let r = Rect::from_min_size(pos2(rect.left(), rect.top() + shown as f32 * 30.0), vec2(rect.width(), 26.0));
        let more = format!("{} more channels: make the window taller to see them", list.len() - shown);
        ui.painter().text(r.left_center(), Align2::LEFT_CENTER, more, theme::regular(11.0), TEXT_DIM);
    }
}

/// ScyCast's settings changed by `f`, as one undo step.
pub(super) fn set_cast(cx: &mut Ctx, label: &str, f: impl FnOnce(&mut reacast::Settings)) {
    cx.edit_once(label, |c: &mut Cast| {
        let mut s = c.settings().clone();
        f(&mut s);
        c.set_settings(s);
    });
}

/// A SHOUTcast address as its host and port (8000 when it names none).
pub(super) fn split_host(host: &str) -> (&str, u16) {
    let host = host.trim();
    match host.rsplit_once(':') {
        Some((h, p)) => match p.parse() {
            Ok(p) => (h, p),
            Err(_) => (host, 8000),
        },
        None => (host, 8000),
    }
}

fn bytes_text(n: u64) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.0} kB", n as f64 / (1 << 10) as f64),
        n => format!("{n} bytes"),
    }
}

pub fn cast(cx: &mut Ctx, ui: &mut Ui, rect: Rect) {
    let Some((s, status, sent)) = cx.read(|c: &mut Cast| (c.settings().clone(), c.status(), c.bytes_sent())) else {
        return;
    };
    let (top, bottom) = split_top(rect, rect.height() - 60.0, 8.0);
    let (server, encoder) = split_left(top, (top.width() - 238.0).max(320.0), 8.0);
    card(ui, server);
    section_title(ui, server, "Server");
    let row = rows(inner(server));
    let max = 255;
    let (host, port) = split_host(&s.host);
    let (host, port) = (host.to_owned(), port);
    if let Some(v) = text_row(cx, ui, row(0), CAST_HOST, "Server", &host, false, max - 6) {
        set_cast(cx, "Set ScyCast server", |s| s.host = format!("{}:{port}", v.trim()));
    }
    if let Some(v) = text_row(cx, ui, row(1), CAST_PORT, "Port", &port.to_string(), false, 5) {
        match v.trim().parse::<u16>() {
            Ok(p) if (1..u16::MAX).contains(&p) => set_cast(cx, "Set ScyCast port", |s| s.host = format!("{host}:{p}")),
            _ => cx.ed.notice = Some(format!("{v} is not a port (1 to 65534)")),
        }
    }
    if let Some(v) = text_row(cx, ui, row(2), CAST_PASSWORD, "Password", &s.password, true, max) {
        set_cast(cx, "Set ScyCast password", |s| s.password = v);
    }
    let texts: [(u64, &str, &str); 4] = [
        (CAST_NAME, "Stream name", &s.description),
        (CAST_GENRE, "Genre", &s.genre),
        (CAST_URL, "URL", &s.url),
        (CAST_TITLE, "Title", &s.title),
    ];
    for (k, (key, label, current)) in texts.into_iter().enumerate() {
        if let Some(v) = text_row(cx, ui, row(3 + k), key, label, current, false, max) {
            set_cast(cx, &format!("Set ScyCast {}", label.to_lowercase()), |s| match key {
                CAST_NAME => s.description = v,
                CAST_GENRE => s.genre = v,
                CAST_URL => s.url = v,
                _ => s.title = v,
            });
        }
    }

    card(ui, encoder);
    section_title(ui, encoder, "Encoder");
    let row = rows(inner(encoder));
    let kbps: Vec<String> = BITRATES.iter().map(|b| format!("{b} kbps")).collect();
    let at = BITRATES.iter().position(|&b| b == s.bitrate);
    if let Some(i) = choice(ui, row(0), "Bitrate", &format!("{} kbps", s.bitrate), &kbps, at) {
        set_cast(cx, "Set ScyCast bitrate", |s| s.bitrate = BITRATES[i]);
    }
    let rates: Vec<String> = RATES.iter().map(|r| format!("{r} Hz")).collect();
    let at = RATES.iter().position(|&r| r == s.sample_rate);
    if let Some(i) = choice(ui, row(1), "Sample rate", &format!("{} Hz", s.sample_rate), &rates, at) {
        set_cast(cx, "Set ScyCast sample rate", |s| s.sample_rate = RATES[i]);
    }
    let modes = ["Mono".to_owned(), "Stereo".to_owned()];
    let at = (s.channels.clamp(1, 2) - 1) as usize;
    if let Some(i) = choice(ui, row(2), "Channels", &modes[at], &modes, Some(at)) {
        set_cast(cx, "Set ScyCast channels", |s| s.channels = i as u32 + 1);
    }
    let knobs = Rect::from_min_max(pos2(encoder.left() + 8.0, row(3).top()), encoder.max - vec2(8.0, 8.0));
    knob_row(cx, ui, knobs, &[(0, "Stream gain")]);

    card(ui, bottom);
    let b = bottom.shrink2(vec2(12.0, 0.0));
    let (sw, line) = split_left(b, 130.0, 8.0);
    switch_param(cx, ui, sw, reacast::BROADCAST, "Broadcast");
    let (public, line) = split_left(line, 160.0, 8.0);
    if toggle(ui, public, s.public, "List in directory") {
        set_cast(cx, "Set ScyCast directory listing", |s| s.public = !s.public);
    }
    let (color, text) = match &cx.ed.notice {
        Some(n) => (theme::PINK, n.clone()),
        None => cast_status(&s, &status, sent),
    };
    status_line(ui, line, color, &text);
    if ui.input(|i| i.pointer.any_click()) {
        cx.ed.notice = None;
    }
}

/// What a ScyCast is doing, for its status line.
pub(super) fn cast_status(s: &reacast::Settings, status: &CastStatus, sent: u64) -> (Color32, String) {
    let (host, port) = split_host(&s.host);
    match status {
        _ if !s.broadcast => (TEXT_DIM, "Not broadcasting".into()),
        CastStatus::NotConnected => (TEXT_DIM, "Not connected".into()),
        CastStatus::Connecting => (theme::YELLOW, format!("Connecting to {host}:{port}…")),
        CastStatus::Connected => (theme::GREEN, format!("Broadcasting to {host}:{port} · {} sent", bytes_text(sent))),
        CastStatus::Error(e) => (theme::PINK, e.clone()),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use scythe_core::FxSlot;
    use scythe_engine::builtin::{stock_slot, stock_state};
    use scythe_engine::fx::FxOwner;

    use crate::app::ScytheApp;
    use crate::ui::fx_editor::{FxEditor, Kind, chain_slots, slot_at};

    /// An app with one track holding `slot`, and the open editor of it.
    pub(crate) fn app_with(slot: FxSlot, kind: Kind) -> (ScytheApp, FxEditor) {
        let mut app = ScytheApp::with_devices(egui::Context::default(), &Default::default(), true);
        app.edit("Add track", |p| {
            let mut track = scythe_core::Track::new("Net");
            track.fx.push(slot);
            p.tracks.push(track);
        });
        let owner = FxOwner::Track(app.project.tracks[0].id);
        let slot = slot_at(&chain_slots(&app, &owner), &[0]).unwrap();
        assert_eq!(super::super::kind_at(&app, &owner, &slot, &[0]), Some(kind), "the editor opens");
        let ed = FxEditor::new(owner, vec![0], &slot, kind);
        (app, ed)
    }

    /// Runs `f` with the editor's context, as a frame of the editor does.
    pub(crate) fn with_cx<R>(app: &mut ScytheApp, ed: &mut FxEditor, f: impl FnOnce(&mut Ctx) -> R) -> R {
        let slots = chain_slots(app, &ed.owner);
        let slot = slot_at(&slots, &ed.path).unwrap();
        let inst = app.engine.fx().instance_at(&ed.owner, &slots, &ed.path).expect("the effect runs");
        let mut cx = Ctx { app, ed, inst, slot, params: Vec::new(), values: Default::default() };
        cx.reload();
        f(&mut cx)
    }

    pub(crate) fn saved(app: &ScytheApp) -> Vec<u8> {
        stock_state(&app.project.tracks[0].fx[0]).expect("a stock state")
    }

    fn stock(name: &str) -> &'static scythe_engine::stock::StockPlugin {
        scythe_engine::stock::by_name(name).unwrap()
    }

    /// REAPER 7.73's fresh ReaStream: receiving, two channels, enabled, identifier `default`.
    fn fresh_stream() -> Vec<u8> {
        let mut c = Vec::new();
        reastream::Settings {
            send: false,
            channels: 2,
            enabled: true,
            identifier: "default".into(),
            host: String::new(),
        }
        .write(&mut c);
        c
    }

    #[test]
    fn stream_edits_are_saved_in_reapers_state_and_undo() {
        let (mut app, mut ed) = app_with(stock_slot(stock("ReaStream"), &fresh_stream()), Kind::Stream);
        let before = saved(&app);
        with_cx(&mut app, &mut ed, |cx| {
            set_stream(cx, "Set ScyStream identifier", |s| s.identifier = "stage left".into());
            cx.set_once(reastream::SEND, 1.0);
            set_stream(cx, "Set ScyStream destination", |s| s.host = "192.168.1.20".into());
            cx.set_once(reastream::CHANNELS, 4.0);
        });
        let state = saved(&app);
        assert_eq!(state.len(), reastream::STATE_LEN);
        assert_eq!(&state[0..12], &[1, 0, 0, 0, 4, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(&state[12..23], b"stage left\0");
        assert_eq!(&state[44..57], b"192.168.1.20\0");
        let back = reastream::Settings::parse(&state).unwrap();
        assert_eq!((back.send, back.channels, back.identifier.as_str()), (true, 4, "stage left"));
        for _ in 0..4 {
            app.undo();
        }
        assert_eq!(saved(&app), before, "each edit is an undo step");
        let running = with_cx(&mut app, &mut ed, |cx| cx.read(|s: &mut Stream| s.settings().clone())).unwrap();
        assert_eq!(running, reastream::Settings::parse(&before).unwrap(), "undo reaches the running effect");
    }

    #[test]
    fn stream_status_says_what_it_does() {
        let mut s = reastream::Settings::parse(&fresh_stream()).unwrap();
        assert_eq!(
            stream_status(&s, true, Some(0), false, 0).1,
            "Waiting for \u{201c}default\u{201d} on UDP port 58710"
        );
        assert_eq!(stream_status(&s, true, Some(2), true, 0), (theme::GREEN, "Receiving 2 channels".into()));
        assert!(stream_status(&s, false, None, false, 0).1.starts_with("Not on the network"));
        s.send = true;
        assert_eq!(
            stream_status(&s, true, None, false, 0).1,
            "Sending 2 channels and MIDI to the local network (broadcast)"
        );
        s.host = "10.0.0.9".into();
        s.channels = 0;
        assert_eq!(stream_status(&s, true, None, false, 3).1, "Sending MIDI to 10.0.0.9 · 3 blocks dropped");
        s.enabled = false;
        assert_eq!(stream_status(&s, true, None, false, 0).1, "Off");
    }

    #[test]
    fn cast_edits_are_saved_in_reapers_state_and_undo() {
        let mut fresh = vec![0u8; reacast::STATE_LEN];
        reacast::Settings {
            gain: 1.0,
            host: "localhost:8000".into(),
            password: String::new(),
            description: String::new(),
            genre: String::new(),
            public: false,
            url: String::new(),
            title: String::new(),
            sample_rate: 44100,
            channels: 2,
            bitrate: 128,
            broadcast: false,
        }
        .write(&mut fresh);
        let (mut app, mut ed) = app_with(stock_slot(stock("ReaCast"), &fresh), Kind::Cast);
        with_cx(&mut app, &mut ed, |cx| {
            set_cast(cx, "Set ScyCast server", |s| s.host = "radio.example:8010".into());
            set_cast(cx, "Set ScyCast password", |s| s.password = "hunter2".into());
            set_cast(cx, "Set ScyCast stream name", |s| s.description = "Live".into());
            set_cast(cx, "Set ScyCast title", |s| s.title = "Encore".into());
            set_cast(cx, "Set ScyCast bitrate", |s| s.bitrate = 192);
            set_cast(cx, "Set ScyCast sample rate", |s| s.sample_rate = 48000);
            set_cast(cx, "Set ScyCast channels", |s| s.channels = 1);
            cx.set_once(reacast::BROADCAST, 1.0);
        });
        let state = saved(&app);
        let s = reacast::Settings::parse(&state).unwrap();
        assert_eq!(
            (s.host.as_str(), s.password.as_str(), s.description.as_str(), s.title.as_str()),
            ("radio.example:8010", "hunter2", "Live", "Encore")
        );
        assert_eq!((s.bitrate, s.sample_rate, s.channels, s.broadcast), (192, 48000, 1, true));
        assert_eq!(&state[1548..1564], &[0x80, 0xbb, 0, 0, 1, 0, 0, 0, 192, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(cast_status(&s, &CastStatus::NotConnected, 0).1, "Not connected");
        app.undo();
        assert!(!reacast::Settings::parse(&saved(&app)).unwrap().broadcast);
        assert_eq!(split_host("radio.example:8010"), ("radio.example", 8010));
        assert_eq!(split_host("radio.example"), ("radio.example", 8000));
    }

    #[test]
    fn ninjam_connects_with_the_typed_login_and_keeps_volumes() {
        let markers = [0xef, 0xbe, 0xad, 0xde, 0x0d, 0xf0, 0xad, 0xde];
        let (mut app, mut ed) = app_with(stock_slot(stock("ReaNINJAM"), &markers), Kind::Ninjam);
        let login = Login { host: "127.0.0.1:1".into(), user: "me".into(), anonymous: true, ..Default::default() };
        let result = with_cx(&mut app, &mut ed, |cx| {
            cx.read(|n: &mut Ninjam| {
                n.set_channel_gain("you@1.2.3.4", 0, db_gain(-3.0));
                n.set_channel_pan("you@1.2.3.4", 0, -0.4);
                n.set_channel_mute("you@1.2.3.4", 0, true);
                n.connect(login.clone())
            })
        });
        assert_eq!(result, Some(Ok(())));
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !matches!(
            with_cx(&mut app, &mut ed, |cx| cx.read(|n: &mut Ninjam| n.status())),
            Some(NinjamStatus::Failed(_))
        ) {
            assert!(std::time::Instant::now() < end, "the refused connection was not reported");
            std::thread::sleep(Duration::from_millis(10));
        }
        let mix = with_cx(&mut app, &mut ed, |cx| cx.read(|n: &mut Ninjam| n.channel_mix("you@1.2.3.4", 0))).unwrap();
        assert!((gain_db(mix.gain) + 3.0).abs() < 1e-4);
        assert_eq!((mix.pan, mix.mute), (-0.4, true), "the mix outlives a failed connection");
        assert_eq!(saved(&app), markers, "REAPER keeps no login in the project");
        assert_eq!(gain_db(reaninjam::NEW_CHANNEL_GAIN).round(), -12.0);
        assert_eq!(db_gain(-60.0), 0.0);
        assert_eq!(ninjam_status(&NinjamStatus::Connected("me@x".into()), "h").1, "Connected as me@x");
        assert_eq!(fresh_login(None, None), (Login { anonymous: true, ..Default::default() }, false));
    }

    #[test]
    fn ninjam_starts_from_the_last_login_kept_outside_the_project() {
        let kept =
            Login { host: "jam.example:2050".into(), user: "me".into(), password: "pw".into(), ..Default::default() };
        let stored = Saved::new(&kept, true);
        assert_eq!(fresh_login(None, Some(stored.clone())), (kept.clone(), true));
        let typed = Login { host: "other.example".into(), ..Default::default() };
        assert_eq!(fresh_login(Some(typed.clone()), Some(stored)), (typed, true), "the instance's own login first");

        let markers = [0xef, 0xbe, 0xad, 0xde, 0x0d, 0xf0, 0xad, 0xde];
        let (mut app, mut ed) = app_with(stock_slot(stock("ReaNINJAM"), &markers), Kind::Ninjam);
        let dir = std::env::temp_dir().join(format!("scythe-ninjam-editor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        app.ninjam_login = crate::ninjam_login::LoginStore::new(dir.join("ninjam.json"));
        with_cx(&mut app, &mut ed, |cx| remember_login(cx, &kept));
        assert_eq!(app.ninjam_login.load().map(|s| s.login()), Some(Login { password: String::new(), ..kept.clone() }));
        ed.remember_password = true;
        with_cx(&mut app, &mut ed, |cx| remember_login(cx, &kept));
        assert_eq!(app.ninjam_login.load().map(|s| s.login()), Some(kept));
        assert_eq!(saved(&app), markers, "the project keeps none of it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_is_cut_on_a_character_boundary() {
        assert_eq!(fit("abcdef", 4), "abcd");
        assert_eq!(fit("caf\u{e9}s", 4), "caf");
        assert_eq!(fit("ok", 31), "ok");
    }
}
