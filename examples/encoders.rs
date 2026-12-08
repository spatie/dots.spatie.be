//! Compares every batch format on the fixtures in `tests/fixtures/batches`.
//!
//! Run with `cargo run --release --example encoders`.

use std::collections::BTreeMap;
use std::error::Error;
use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

use app::testing::{batch_formats, six_byte_entries};

fn main() -> Result<(), Box<dyn Error>> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/batches");
    let mut fixtures = Vec::new();
    for entry in std::fs::read_dir(&directory)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "bin") {
            fixtures.push(path);
        }
    }
    fixtures.sort();

    println!(
        "{:<16} {:<10} {:>7} {:>8} {:>10} {:>12} {:>12}",
        "fixture", "format", "pixels", "bytes", "bytes/px", "encode ns/px", "decode ns/px"
    );
    for path in fixtures {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let pixels: BTreeMap<usize, [u8; 3]> = six_byte_entries(&std::fs::read(&path)?).into_iter().collect();
        for format in batch_formats() {
            let messages = (format.encode)(&pixels);
            let bytes: usize = messages.iter().map(|message| message.len()).sum();
            if (format.decode)(&messages) != pixels.iter().map(|(&index, &color)| (index, color)).collect::<Vec<_>>() {
                return Err(format!("{} does not round-trip {name}", format.name).into());
            }
            let encode = fastest(|| {
                black_box((format.encode)(black_box(&pixels)));
            });
            let decode = fastest(|| {
                black_box((format.decode)(black_box(&messages)));
            });
            let count = pixels.len() as f64;
            println!(
                "{:<16} {:<10} {:>7} {:>8} {:>10.3} {:>12.1} {:>12.1}",
                name,
                format.name,
                pixels.len(),
                bytes,
                bytes as f64 / count,
                encode.as_nanos() as f64 / count,
                decode.as_nanos() as f64 / count,
            );
        }
    }
    Ok(())
}

/// The fastest single run in about 200 ms of repeats, which hides scheduler noise.
fn fastest(mut run: impl FnMut()) -> Duration {
    let started = Instant::now();
    let mut fastest = Duration::MAX;
    while started.elapsed() < Duration::from_millis(200) {
        let run_started = Instant::now();
        run();
        fastest = fastest.min(run_started.elapsed());
    }
    fastest
}
