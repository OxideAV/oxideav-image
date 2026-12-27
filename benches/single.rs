//! What the gateway itself costs on a single picture: open + decode
//! and encode through the registry, with a trivial synthetic format
//! (the crate's test fixture: a header and the planes as stored
//! bytes) so the figures are the gateway's own work, not a codec's.
//!
//! `cargo bench --bench single` prints, per case, the median time of
//! one call, the heap allocations of one call and the bytes they ask
//! for. The layer model must leave all three where they were for a
//! one-picture file: run it before and after a change to `open` /
//! `encode` / `Image`. The "layers asked" case is the same open with
//! `OpenOptions::layers` set, on a decoder that has no such option.
//!
//! `SINGLE_BENCH_RUNS` (default 9) sets the number of timed batches,
//! `SINGLE_BENCH_ONLY=<substring>` runs the matching cases only.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use oxideav_image::{
    Image, OpenOptions, PixelFormat, SaveOptions, decode_bytes, decode_bytes_with, encode,
};

#[path = "../src/fixture.rs"]
#[allow(dead_code)]
mod fixture;

/// Counts every allocation (and the bytes asked for) of the process.
struct Counting;

static CALLS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

// SAFETY: every call is forwarded unchanged to the system allocator;
// the counters are side effects only.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        CALLS.fetch_add(1, Relaxed);
        BYTES.fetch_add(layout.size() as u64, Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        CALLS.fetch_add(1, Relaxed);
        BYTES.fetch_add(layout.size() as u64, Relaxed);
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        CALLS.fetch_add(1, Relaxed);
        BYTES.fetch_add(new_size as u64, Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn env(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Median nanoseconds of one call over `runs` batches, and the
/// allocations / bytes of one call (measured on a call of its own).
fn measure<T>(label: &str, runs: usize, mut call: impl FnMut() -> T) {
    if let Ok(only) = std::env::var("SINGLE_BENCH_ONLY")
        && !label.contains(&only)
    {
        return;
    }
    // Warm up, and size the batch to about 20 ms.
    let t = Instant::now();
    std::hint::black_box(call());
    let once = t.elapsed().as_nanos().max(1);
    let batch = (20_000_000 / once).clamp(1, 20_000) as usize;
    let mut times = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t = Instant::now();
        for _ in 0..batch {
            std::hint::black_box(call());
        }
        times.push(t.elapsed().as_nanos() / batch as u128);
    }
    times.sort_unstable();
    let (c0, b0) = (CALLS.load(Relaxed), BYTES.load(Relaxed));
    let out = call();
    let (c1, b1) = (CALLS.load(Relaxed), BYTES.load(Relaxed));
    std::hint::black_box(out);
    println!(
        "{label:<44} {:>10.2} us  {:>4} allocations  {:>10} bytes",
        times[times.len() / 2] as f64 / 1000.0,
        c1 - c0,
        b1 - b0
    );
}

fn main() {
    let ctx = fixture::ctx();
    let runs = env("SINGLE_BENCH_RUNS", 9).max(1);
    println!(
        "one picture through the registry (median of {runs} batches); Image is {} bytes",
        std::mem::size_of::<Image>()
    );
    for (name, w, h, format) in [
        ("rgba 64x64", 64u32, 64u32, PixelFormat::Rgba),
        ("rgba 1920x1080", 1920, 1080, PixelFormat::Rgba),
        ("yuv420p 1920x1080", 1920, 1080, PixelFormat::Yuv420P),
    ] {
        let mut fx = fixture::Fixture::new(w, h, format);
        fx.push_gradient(0, 7);
        let bytes = fx.encode();
        let file = decode_bytes(&ctx, &bytes).expect("fixture opens");
        let img = file.primary().clone();
        let opts = SaveOptions::default();
        measure(&format!("open + decode, {name}"), runs, || {
            decode_bytes(&ctx, &bytes).expect("fixture opens")
        });
        // The fixture's decoder declares no `layers` option: asking
        // for layers must cost what not asking costs.
        let layered = OpenOptions::new().with_layers(true);
        measure(
            &format!("open + decode, layers asked, {name}"),
            runs,
            || decode_bytes_with(&ctx, &bytes, &layered).expect("fixture opens"),
        );
        measure(&format!("encode, {name}"), runs, || {
            encode(&ctx, &img, fixture::CONTAINER, &opts).expect("fixture encodes")
        });
        measure(&format!("clone of the picture, {name}"), runs, || {
            img.clone()
        });
    }
}
