//! Parameter changes reach effects on the audio thread (automation, modulation), so they must
//! not allocate there: they are made while a counting allocator looks on.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use scythe_engine::fx::ProcessContext;
use scythe_engine::stock::{StockContext, by_name};

struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            COUNT.with(|c| c.set(c.get() + 1));
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            COUNT.with(|c| c.set(c.get() + 1));
        }
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            COUNT.with(|c| c.set(c.get() + 1));
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// ReaFIR in EQ mode with three points at an FFT size of 8192.
fn reafir() -> Vec<u8> {
    let points = [(200.0f32, 0.0f32), (1000.0, -6.0), (4000.0, -12.0)];
    let mut c = Vec::new();
    for w in [0x129c, (-90f32).to_bits(), 24f32.to_bits(), 8192, 1f32.to_bits(), 0, 3, 3] {
        c.extend(u32::to_le_bytes(w));
    }
    for (hz, db) in points {
        c.extend(hz.to_le_bytes());
        c.extend(db.to_le_bytes());
    }
    c.extend(0u32.to_le_bytes());
    for v in [0.0f32, 0.008_016_032, 1.0, 3.162_277_8e-5, 0.125] {
        c.extend(v.to_le_bytes());
    }
    for w in [0u32, 0, 0x0200_0002] {
        c.extend(w.to_le_bytes());
    }
    c.extend(1f32.to_le_bytes());
    c
}

#[test]
fn reafir_gain_changes_neither_allocate_nor_free() {
    let cx = StockContext { sample_rate: 48000, project_dir: None, hardware: None, render: false };
    let ctx = ProcessContext {
        midi: None,
        midi_from: 0,
        sample_rate: 48000,
        position: 0,
        playing: true,
        notes: None,
        live: &[],
        live_channel: None,
        aux: None,
        bpm: 120.0,
    };
    let mut fx = (by_name("ReaFir (FFT EQ+Dynamics Processor)").unwrap().create)(&reafir(), &cx).unwrap();
    let block: Vec<f32> = (0..512).map(|i| 0.8 * (i as f32 * 0.07).sin()).collect();
    let (mut l, mut r) = (block.clone(), block.clone());
    fx.process(&mut l, &mut r, &ctx);
    COUNT.with(|c| c.set(0));
    COUNTING.with(|c| c.set(true));
    for (i, db) in [-6.0, 3.0, -60.0, 0.0].into_iter().enumerate() {
        fx.set_param(4, db);
        fx.set_normalized(4, i as f64 / 4.0);
        fx.process(&mut l, &mut r, &ctx);
    }
    COUNTING.with(|c| c.set(false));
    assert_eq!(COUNT.with(Cell::get), 0);
}

/// ReaVocode lays its bands out again when the band count changes, on the audio thread.
#[test]
fn reavocode_band_count_changes_neither_allocate_nor_free() {
    let cx = StockContext { sample_rate: 48000, project_dir: None, hardware: None, render: false };
    let carrier: Vec<f32> = (0..512).map(|i| 0.3 * ((i % 100) as f32 / 50.0 - 1.0)).collect();
    let ctx = ProcessContext {
        midi: None,
        midi_from: 0,
        sample_rate: 48000,
        position: 0,
        playing: true,
        notes: None,
        live: &[],
        live_channel: None,
        aux: Some((&carrier, &carrier)),
        bpm: 120.0,
    };
    let mut state = 6u32.to_le_bytes().to_vec();
    for v in scythe_engine::stock::reavocode::DEFAULTS {
        state.extend(v.to_le_bytes());
    }
    let mut fx = (by_name("ReaVocode").unwrap().create)(&state, &cx).unwrap();
    let block: Vec<f32> = (0..512).map(|i| 0.8 * (i as f32 * 0.07).sin()).collect();
    let (mut l, mut r) = (block.clone(), block.clone());
    fx.process(&mut l, &mut r, &ctx);
    COUNT.with(|c| c.set(0));
    COUNTING.with(|c| c.set(true));
    for (i, bands) in [144.0, 4.0, 32.0, 13.0].into_iter().enumerate() {
        fx.set_param(2, bands);
        fx.process(&mut l, &mut r, &ctx);
        fx.set_normalized(2, i as f64 / 4.0);
        fx.process(&mut l, &mut r, &ctx);
    }
    COUNTING.with(|c| c.set(false));
    assert_eq!(COUNT.with(Cell::get), 0);
}
