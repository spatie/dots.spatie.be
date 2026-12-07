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
    use std::io::Read;

    assert_eq!(message[0], 0, "Not a snapshot message");
    let mut pixels = Vec::new();
    flate2::read::ZlibDecoder::new(&message[1..])
        .read_to_end(&mut pixels)
        .expect("Snapshot is not valid zlib data");
    assert_eq!(pixels.len(), crate::services::canvas::SIZE.pow(2) * 3);
    pixels
}
