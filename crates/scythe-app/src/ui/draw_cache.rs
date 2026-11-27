//! Shapes the arrange view built in an earlier frame from the same inputs, so a frame that
//! changes nothing about an item (idle, playing, meters moving) does not build it again.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Color32, Mesh, Rect, Shape, Stroke};
use scythe_core::envelope::{Envelope, EnvelopeKind};
use scythe_core::midi::TimedNote;
use scythe_core::{ItemId, TempoMap, TrackId};
use scythe_engine::Media;

use crate::app::ItemView;
use crate::ui::midi_editor::Take;

/// Where on screen a waveform is drawn and in what colour; with the item and its media, all
/// that its mesh depends on.
#[derive(Clone, Copy, PartialEq)]
pub struct WavePlace {
    pub start: f64,
    pub pps: f64,
    pub left: f32,
    pub wave: Rect,
    pub visible: Rect,
    pub fill: Color32,
    pub peaks: bool,
}

/// Where on screen the notes of a MIDI item are drawn and in what colour.
#[derive(Clone, Copy, PartialEq)]
pub struct NotesPlace {
    pub start: f64,
    pub pps: f64,
    pub left: f32,
    pub area: Rect,
    pub clip: Rect,
    pub color: Color32,
}

struct Notes {
    notes: Arc<Vec<TimedNote>>,
    place: NotesPlace,
    mesh: Arc<Mesh>,
    used: u64,
}

/// Where on screen an envelope's line is drawn and how.
#[derive(Clone, Copy, PartialEq)]
pub struct LinePlace {
    pub start: f64,
    pub pps: f64,
    pub left: f32,
    pub lane: Rect,
    pub clip: Rect,
    pub stroke: Stroke,
}

struct Line {
    envelope: Envelope,
    place: LinePlace,
    shape: Shape,
    used: u64,
}

struct EditorTake {
    item: ItemView,
    tempo: TempoMap,
    take: Take,
    used: u64,
}

struct Wave {
    item: ItemView,
    media: Arc<Media>,
    place: WavePlace,
    mesh: Arc<Mesh>,
    used: u64,
}

#[derive(Default)]
pub struct DrawCache {
    frame: u64,
    waves: HashMap<ItemId, Wave>,
    notes: HashMap<ItemId, Notes>,
    lines: HashMap<(TrackId, EnvelopeKind), Line>,
    takes: HashMap<ItemId, EditorTake>,
}

impl DrawCache {
    /// Starts a frame: what the last frame did not draw is dropped.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
        let frame = self.frame;
        self.waves.retain(|_, w| w.used + 1 >= frame);
        self.notes.retain(|_, n| n.used + 1 >= frame);
        self.lines.retain(|_, l| l.used + 1 >= frame);
        self.takes.retain(|_, t| t.used + 1 >= frame);
    }

    /// The waveform mesh of `item` from `media` at `place`, built by `build` unless the last
    /// one was built from the same.
    pub fn wave(
        &mut self,
        item: &ItemView,
        media: &Arc<Media>,
        place: WavePlace,
        build: impl FnOnce() -> Mesh,
    ) -> Arc<Mesh> {
        let frame = self.frame;
        if let Some(w) = self.waves.get_mut(&item.id)
            && w.item.same(item)
            && Arc::ptr_eq(&w.media, media)
            && w.place == place
        {
            w.used = frame;
            return w.mesh.clone();
        }
        let mesh = Arc::new(build());
        let wave = Wave { item: item.clone(), media: media.clone(), place, mesh: mesh.clone(), used: frame };
        self.waves.insert(item.id, wave);
        mesh
    }

    /// The mesh of the MIDI item `id` showing `notes` at `place`, built by `build` unless the
    /// last one was built from the same.
    pub fn notes(
        &mut self,
        id: ItemId,
        notes: &Arc<Vec<TimedNote>>,
        place: NotesPlace,
        build: impl FnOnce() -> Mesh,
    ) -> Arc<Mesh> {
        let frame = self.frame;
        if let Some(n) = self.notes.get_mut(&id)
            && Arc::ptr_eq(&n.notes, notes)
            && n.place == place
        {
            n.used = frame;
            return n.mesh.clone();
        }
        let mesh = Arc::new(build());
        self.notes.insert(id, Notes { notes: notes.clone(), place, mesh: mesh.clone(), used: frame });
        mesh
    }

    /// The line of `envelope` on `track` at `place`, built by `build` unless the last one was
    /// built from the same.
    pub fn envelope_line(
        &mut self,
        track: TrackId,
        envelope: &Envelope,
        place: LinePlace,
        build: impl FnOnce() -> Shape,
    ) -> Shape {
        let frame = self.frame;
        let key = (track, envelope.kind);
        if let Some(l) = self.lines.get_mut(&key)
            && l.place == place
            && l.envelope == *envelope
        {
            l.used = frame;
            return l.shape.clone();
        }
        let shape = build();
        self.lines.insert(key, Line { envelope: envelope.clone(), place, shape: shape.clone(), used: frame });
        shape
    }

    /// The take the MIDI editor read from `item` with `tempo`, unless either changed since.
    pub fn editor_take(&mut self, item: &ItemView, tempo: &TempoMap) -> Option<Take> {
        let frame = self.frame;
        let t = self.takes.get_mut(&item.id).filter(|t| t.item.same(item) && t.tempo == *tempo)?;
        t.used = frame;
        Some(t.take.clone())
    }

    pub fn keep_editor_take(&mut self, item: ItemView, tempo: TempoMap, take: &Take) {
        let editor = EditorTake { item, tempo, take: take.clone(), used: self.frame };
        self.takes.insert(editor.item.id, editor);
    }
}
