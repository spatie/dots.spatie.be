use laravel::Application;
use laravel::foundation::ApplicationBuilder;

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

/// Decompress a batch message into its pixel indices and RGB colors.
pub fn inflate_batch(message: &[u8]) -> Vec<(usize, [u8; 3])> {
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
