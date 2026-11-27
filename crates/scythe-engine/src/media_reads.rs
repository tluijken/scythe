//! What an offline render reads of each media file, so it decodes only that: REAPER reads
//! media from disk as it plays, and a render of one minute of a long set should not decode the
//! whole set first.

use std::collections::HashMap;
use std::path::PathBuf;

use scythe_core::{Project, Source, TimeRange};

/// Seconds of project time around a render's range that its graph may read: plugin latency is
/// pre-rolled before the range and read ahead past it. A render whose latency reaches further
/// loads every file whole first (`MediaPool::covers`).
pub const MARGIN: f64 = 1.0;

/// What a render reads of one file.
#[derive(Debug, Clone, PartialEq)]
pub enum Reads {
    /// Every frame: the take is processed, warped, a section, or loops from before the file.
    Whole,
    /// Spans in seconds of the file. `wraps` when a looped item reads them, which reads the
    /// file's start again when the file ends within them.
    Spans { spans: Vec<(f64, f64)>, wraps: bool },
}

/// The project time a render of `ranges` covers (`MARGIN` wider, merged), and what it reads of
/// each file its items' active takes play there. Files only items elsewhere play are left out.
pub fn plan(project: &Project, ranges: &[TimeRange]) -> (Vec<(f64, f64)>, HashMap<PathBuf, Reads>) {
    let mut window: Vec<(f64, f64)> = ranges.iter().map(|r| (r.start - MARGIN, r.end + MARGIN)).collect();
    window.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (a, b) in window {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let mut files: HashMap<PathBuf, Reads> = HashMap::new();
    for item in project.tracks.iter().flat_map(|t| &t.items) {
        let Some(take) = item.take() else { continue };
        let Some(file) = take.source.file() else { continue };
        // Take effects run on past the item's end.
        let end = item.position + item.length + crate::chain::TAKE_FX_TAIL + 0.1;
        let hits: Vec<(f64, f64)> = merged
            .iter()
            .map(|&(a, b)| (a.max(item.position), b.min(item.position + item.length)))
            .filter(|&(a, b)| a <= b)
            .collect();
        if !merged.iter().any(|&(a, b)| a < end && item.position < b) {
            continue;
        }
        let path = scythe_core::rpp::resolve_media_path(project, file);
        let straight = matches!(take.source, Source::File(_))
            && take.processing(project.default_pitch_mode).is_none()
            && !take.is_warped();
        let at = |t: f64| take.source_offset + (t - item.position) * take.playrate;
        let mut spans: Vec<(f64, f64)> =
            hits.iter().map(|&(a, b)| (at(a).min(at(b)), at(a).max(at(b)))).map(|(lo, hi)| (lo.max(0.0), hi)).collect();
        // An item heard only in its effects' tail still needs its file's channels.
        if spans.is_empty() {
            spans.push((0.0, 0.0));
        }
        for s in &mut spans {
            s.1 = s.1.max(s.0 + 0.01);
        }
        let before_start = item.looped && hits.iter().any(|&(a, b)| at(a).min(at(b)) < 0.0);
        let reads = if straight && !before_start { Reads::Spans { spans, wraps: item.looped } } else { Reads::Whole };
        match (files.get_mut(&path), reads) {
            (None, reads) => {
                files.insert(path, reads);
            }
            (Some(have), Reads::Whole) => *have = Reads::Whole,
            (Some(Reads::Spans { spans: have, wraps: w }), Reads::Spans { spans, wraps }) => {
                have.extend(spans);
                *w |= wraps;
            }
            (Some(Reads::Whole), _) => {}
        }
    }
    (merged, files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use scythe_core::{Item, Take};

    fn project(items: Vec<Item>) -> Project {
        let mut p = Project::default();
        let id = p.add_track("t");
        p.track_mut(id).unwrap().items = items.into();
        p
    }

    fn item(file: &str, position: f64, length: f64) -> Item {
        Item::new(position, length, Take::from_file(PathBuf::from(file)))
    }

    #[test]
    fn reads_the_parts_of_files_that_play_in_the_range() {
        let mut offset = item("/a.wav", 10.0, 100.0);
        offset.takes[0].source_offset = 5.0;
        let p = project(vec![offset, item("/b.wav", 500.0, 10.0)]);
        let (window, files) = plan(&p, &[TimeRange::new(30.0, 40.0)]);
        assert_eq!(window, vec![(29.0, 41.0)]);
        assert_eq!(files.len(), 1, "b plays far from the range: {files:?}");
        assert_eq!(files[&PathBuf::from("/a.wav")], Reads::Spans { spans: vec![(24.0, 36.0)], wraps: false });
    }

    #[test]
    fn processed_and_looped_from_before_the_start_read_the_whole_file() {
        let mut faster = item("/a.wav", 0.0, 100.0);
        faster.takes[0].playrate = 2.0;
        let mut looped = item("/b.wav", 0.0, 100.0);
        looped.looped = true;
        looped.takes[0].source_offset = -40.0;
        let mut looped_later = item("/c.wav", 0.0, 100.0);
        looped_later.looped = true;
        let p = project(vec![faster, looped, looped_later]);
        let (_, files) = plan(&p, &[TimeRange::new(30.0, 40.0)]);
        assert_eq!(files[&PathBuf::from("/a.wav")], Reads::Whole);
        assert_eq!(files[&PathBuf::from("/b.wav")], Reads::Whole);
        assert_eq!(files[&PathBuf::from("/c.wav")], Reads::Spans { spans: vec![(29.0, 41.0)], wraps: true });
    }

    #[test]
    fn an_item_heard_only_in_its_effects_tail_loads_its_file() {
        let p = project(vec![item("/a.wav", 0.0, 28.5)]);
        let (_, files) = plan(&p, &[TimeRange::new(30.0, 40.0)]);
        assert!(matches!(&files[&PathBuf::from("/a.wav")], Reads::Spans { .. }), "{files:?}");
    }
}
