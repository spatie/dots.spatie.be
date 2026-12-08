use std::collections::BTreeMap;

use axum::body::Bytes;
use laravel::Application;
use laravel::foundation::ApplicationBuilder;

use crate::services::canvas::batch_message;
use crate::services::wire;

type Pixels = BTreeMap<usize, [u8; 3]>;
type Entries = Vec<(usize, [u8; 3])>;

/// One way to encode a tick of changed pixels, with the decoder that reads it back.
pub struct BatchFormat {
    pub name: &'static str,
    pub encode: fn(&Pixels) -> Vec<Bytes>,
    pub decode: fn(&[Bytes]) -> Entries,
}

/// Every batch format the server has used, so benchmarks compare them on the same pixels.
pub fn batch_formats() -> Vec<BatchFormat> {
    vec![
        BatchFormat {
            name: "six-byte",
            encode: |pixels| {
                let mut batch = vec![1];
                for (&index, color) in pixels {
                    batch.extend_from_slice(&(index as u32).to_le_bytes()[..3]);
                    batch.extend_from_slice(color);
                }
                vec![batch.into()]
            },
            decode: |messages| six_byte_entries(&messages[0][1..]),
        },
        BatchFormat {
            name: "rgb-runs",
            encode: |pixels| {
                let pixels: Vec<_> = pixels.iter().map(|(&index, &color)| (index as u32, color)).collect();
                vec![batch_message(&pixels)]
            },
            decode: |messages| inflate_batch(&messages[0]),
        },
        BatchFormat {
            name: "v4",
            encode: |pixels| {
                let pixels: Vec<_> = pixels.iter().map(|(&index, &color)| (index as u32, color)).collect();
                wire::tick_frames(&wire::Tick {
                    pixels: &pixels,
                    ..wire::Tick::default()
                })
            },
            decode: |messages| {
                let mut pixels: Entries = messages
                    .iter()
                    .flat_map(|message| wire::read_tick(message).expect("The tick is not valid").pixels)
                    .map(|(index, color)| (index as usize, color))
                    .collect();
                pixels.sort_unstable();
                pixels
            },
        },
    ]
}

/// Read six-byte entries: a three-byte little-endian index, then RGB.
pub fn six_byte_entries(data: &[u8]) -> Entries {
    data.as_chunks::<6>()
        .0
        .iter()
        .map(|entry| {
            let index = u32::from_le_bytes([entry[0], entry[1], entry[2], 0]) as usize;
            (index, [entry[3], entry[4], entry[5]])
        })
        .collect()
}

/// Create a fresh application for tests, reading `.env.testing` or `.env` with the overrides below.
pub fn create() -> Application {
    configure().create()
}

pub fn configure() -> ApplicationBuilder {
    crate::configure().for_testing(env!("CARGO_MANIFEST_DIR")).with_envs([
        ("APP_ENV", "testing"),
        ("APP_DEBUG", "true"),
        ("CACHE_STORE", "memory"),
        ("FILESYSTEM_DISK", "local"),
        ("QUEUE_CONNECTION", "sync"),
        ("SESSION_DRIVER", "cookie"),
    ])
}

/// Decompress a snapshot message into its RGB pixels.
pub fn inflate_snapshot(message: &[u8]) -> Vec<u8> {
    assert_eq!(message[0], 0, "Not a snapshot message");
    let pixels = inflate(&message[1..]);
    assert_eq!(pixels.len(), crate::services::canvas::SIZE.pow(2) * 3);
    pixels
}

/// The board's RGB pixels from the snapshot messages of a `/ws/v4` sync.
pub fn snapshot_pixels(parts: &[Bytes]) -> Vec<u8> {
    let (last, earlier) = parts.split_last().expect("A snapshot has at least one part");
    assert!(earlier.iter().all(|part| part[0] == wire::SNAPSHOT_PART) && last[0] == wire::SNAPSHOT_END);
    let compressed: Vec<u8> = parts.iter().flat_map(|part| part[1..].iter().copied()).collect();
    let pixels = inflate(&compressed);
    assert_eq!(pixels.len(), crate::services::canvas::SIZE.pow(2) * 3);
    pixels
}

/// A `/ws/v4` pixel upload.
pub fn upload(pixels: &[wire::Pixel]) -> Vec<u8> {
    let mut message = vec![wire::PIXELS];
    wire::write_pixels(&mut message, pixels);
    message
}

/// Decompress a batch message into its pixel indices and RGB colors.
pub fn inflate_batch(message: &[u8]) -> Entries {
    assert_eq!(message[0], 1, "Not a batch message");
    let runs = inflate(&message[1..]);
    let mut bytes = runs.iter().copied();
    fn varint(bytes: &mut impl Iterator<Item = u8>) -> usize {
        let mut value = 0;
        for shift in (0..).step_by(7) {
            let byte = bytes.next().expect("Batch ends inside a varint");
            value |= usize::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                break;
            }
        }
        value
    }
    let (mut pixels, mut index) = (Vec::new(), 0);
    while bytes.len() > 0 {
        index += varint(&mut bytes);
        for _ in 0..varint(&mut bytes) {
            let color = [(); 3].map(|_| bytes.next().expect("Batch ends inside a color"));
            pixels.push((index, color));
            index += 1;
        }
    }
    pixels
}

fn inflate(data: &[u8]) -> Vec<u8> {
    use std::io::Read;

    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(data)
        .read_to_end(&mut bytes)
        .expect("Message is not valid zlib data");
    bytes
}
