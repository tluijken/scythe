//! The tuners of the project: every ScyTune (ReaTune) on a track, and the pitch it hears. A
//! band keeps one with correction off on an input track as its guitar and bass tuner; phones
//! and the stage tablet show it. Reading it only loads the atomics the effect writes, so the
//! audio thread never waits for a tuner display.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use scythe_core::FxSlot;
use scythe_engine::fx::{FxInstance, FxOwner};
use scythe_engine::stock::reatune::{Tune, TuneReading};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ApiError, json};
use crate::Session;

/// How long the `tuner` event keeps coming after a `tuner.read` that asked to watch.
pub const WATCH: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "cmd")]
pub enum TunerCommand {
    /// Every ScyTune (ReaTune) on a track, containers included, with the pitch it hears now.
    /// With `watch` the `tuner` event brings the same list about 20 times a second for the
    /// next 5 seconds; a tuner display asks again before they run out.
    #[serde(rename = "tuner.read")]
    Read {
        #[serde(default)]
        watch: bool,
    },
}

/// One tuner and what it hears.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TunerReading {
    /// The track's id.
    pub track: u64,
    /// The track's position among the tracks, from 0.
    pub track_index: usize,
    /// The track's name, empty when it has none.
    pub track_name: String,
    /// `track` for the track's chain, `input` for its record input chain.
    pub chain: String,
    /// Position of the effect in its chain, from 0.
    pub fx_index: usize,
    /// The containers holding it, outermost first, as `fx.*` commands take them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inside: Vec<usize>,
    /// What it hears; `null` while there is no clear pitch, or the effect is bypassed or not
    /// running.
    pub pitch: Option<Pitch>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pitch {
    /// The nearest note, `A3`.
    pub note: String,
    /// Its MIDI note number.
    pub midi: i32,
    /// Cents above that note, -50 to 50.
    pub cents: f64,
    pub hz: f64,
}

/// The tuners' shared readings, fetched from their effects once each, and how long someone
/// watches them.
#[derive(Default)]
pub struct Tuners {
    readings: HashMap<usize, (Arc<FxInstance>, Arc<TuneReading>)>,
    /// Where the tuners are, as of a session revision.
    found: Option<(u64, Vec<Place>)>,
    watch_until: Option<Instant>,
}

impl Tuners {
    /// Whether a client asked to watch the tuners recently.
    pub fn watched(&self, now: Instant) -> bool {
        self.watch_until.is_some_and(|until| now < until)
    }

    /// The reading `inst` shares. Getting it locks the effect, which the audio thread would
    /// skip for a block, so it is fetched once per instance.
    fn reading(&mut self, inst: &Arc<FxInstance>) -> Option<Arc<TuneReading>> {
        let key = Arc::as_ptr(inst) as usize;
        if let Some((_, reading)) = self.readings.get(&key) {
            return Some(reading.clone());
        }
        let reading = inst.with(|e| e.as_any_mut()?.downcast_mut::<Tune>().map(|t| t.reading())).flatten()?;
        self.readings.insert(key, (inst.clone(), reading.clone()));
        Some(reading)
    }
}

fn is_tune(slot: &FxSlot) -> bool {
    slot.plugin()
        .filter(|c| c.name() == "VST")
        .and_then(|c| c.args().into_iter().next())
        .and_then(|display| scythe_engine::stock::find(&display))
        .is_some_and(|p| p.name == "ReaTune")
}

fn walk(slots: &[FxSlot], path: &mut Vec<usize>, out: &mut Vec<(Vec<usize>, bool)>) {
    for (i, slot) in slots.iter().enumerate() {
        path.push(i);
        if is_tune(slot) {
            out.push((path.clone(), slot.enabled));
        } else if slot.is_container() {
            walk(&slot.container_children(), path, out);
        }
        path.pop();
    }
}

/// Where a tuner is.
#[derive(Clone)]
struct Place {
    track_index: usize,
    input: bool,
    path: Vec<usize>,
    enabled: bool,
}

fn find(session: &Session) -> Vec<Place> {
    let mut out = Vec::new();
    for (track_index, track) in session.project.tracks.iter().enumerate() {
        for (input, slots) in [(false, &track.fx), (true, &track.input_fx())] {
            let mut found = Vec::new();
            walk(slots, &mut Vec::new(), &mut found);
            out.extend(found.into_iter().map(|(path, enabled)| Place { track_index, input, path, enabled }));
        }
    }
    out
}

/// Every tuner on a track, in track order, with what it hears.
pub fn read(session: &mut Session) -> Vec<TunerReading> {
    let mut tuners = std::mem::take(&mut session.tuners);
    // Read 20 times a second while watched: the chains are only searched again after an edit.
    let revision = session.revision();
    if tuners.found.as_ref().is_none_or(|(r, _)| *r != revision) {
        tuners.found = Some((revision, find(session)));
    }
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for Place { track_index, input, path, enabled } in tuners.found.as_ref().map(|(_, f)| f.clone()).unwrap_or_default()
    {
        let Some(track) = session.project.tracks.get(track_index) else { continue };
        let inst = if input {
            session.engine.fx().instance_at(&FxOwner::Input(track.id), &track.input_fx(), &path)
        } else {
            session.engine.fx().instance_at(&FxOwner::Track(track.id), &track.fx, &path)
        };
        let reading = inst.as_ref().and_then(|inst| {
            seen.push(Arc::as_ptr(inst) as usize);
            tuners.reading(inst)
        });
        let pitch = reading.filter(|_| enabled).and_then(|r| r.detected()).map(|d| Pitch {
            note: d.name,
            midi: d.note,
            cents: (d.cents * 10.0).round() / 10.0,
            hz: (d.hz * 100.0).round() / 100.0,
        });
        let (fx_index, inside) = path.split_last().map(|(i, rest)| (*i, rest.to_vec())).unwrap_or_default();
        out.push(TunerReading {
            track: track.id.0,
            track_index,
            track_name: track.name.clone(),
            chain: if input { "input" } else { "track" }.into(),
            fx_index,
            inside,
            pitch,
        });
    }
    tuners.readings.retain(|key, _| seen.contains(key));
    session.tuners = tuners;
    out
}

pub fn execute(session: &mut Session, command: TunerCommand) -> Result<Value, ApiError> {
    match command {
        TunerCommand::Read { watch } => {
            if watch {
                session.tuners.watch_until = Some(Instant::now() + WATCH);
            }
            Ok(serde_json::json!({ "tuners": json(read(session)) }))
        }
    }
}
