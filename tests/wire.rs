//! Keeps `tests/fixtures/wire.json` in step with the encoder. `tests/canvas-wire.test.mjs` reads the same file,
//! so the server and the browser cannot drift apart. Run `UPDATE_FIXTURES=1 cargo test --test wire` to rewrite it.

use app::services::wire::{self, Pixel, Position, Profile, RosterEvent, Tick};
use serde_json::{Value, json};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(hex: &Value) -> Vec<u8> {
    let hex = hex.as_str().expect("A hex string");
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("A hex byte"))
        .collect()
}

fn roster_json(roster: &[RosterEvent]) -> Value {
    roster
        .iter()
        .map(|(id, profile)| {
            let profile = profile.as_ref().map(|profile| {
                json!({
                    "name": profile.name,
                    "color": profile.color,
                    "x": profile.position.map(|position| position.0),
                    "y": profile.position.map(|position| position.1),
                })
            });
            json!([id, profile])
        })
        .collect()
}

fn tick_json(tick: &Tick) -> Value {
    let frames = wire::tick_frames(tick);
    assert_eq!(frames.len(), 1);
    json!({
        "hex": hex(&frames[0]),
        "deflated": frames[0][1] & 1 == 1,
        "interval": tick.interval,
        "changed": tick.changed,
        "roster": roster_json(tick.roster),
        "cursors": tick.cursors.iter().map(|&(id, position)| json!([id, position.map(|p| p.0), position.map(|p| p.1)])).collect::<Value>(),
        "pixels": pixels_json(tick.pixels),
    })
}

fn pixels_json(pixels: &[Pixel]) -> Value {
    pixels
        .iter()
        .map(|&(index, [red, green, blue])| json!([index, u32::from_be_bytes([0, red, green, blue])]))
        .collect()
}

fn fixture() -> Value {
    let named = |name: &str, color, position: Position| {
        Some(Profile {
            name: Some(name.into()),
            color,
            position,
        })
    };
    let anonymous = Some(Profile {
        name: None,
        color: wire::DEFAULT_COLOR,
        position: None,
    });
    let roster = [
        (3, named("Alice", 0x12abef, Some((0, 999)))),
        (9, anonymous.clone()),
        (200, named("Zoë ✏️", wire::DEFAULT_COLOR, None)),
        (4_000_000_000, None),
    ];
    let cursors = [(1, Some((999, 0))), (300, None), (70_000, Some((512, 513)))];
    let stroke: Vec<Pixel> = (0..40)
        .flat_map(|row| (0..10).map(move |column| (250_300 + row * 1000 + column, [0x02, 0xbe, 0x01])))
        .chain((0..10).map(|column| (999_990 + column, [column as u8, 7, 255])))
        .collect();
    let upload = [
        (257, [0, 255, 1]),
        (258, [0, 255, 1]),
        (259, [9, 8, 7]),
        (197_123, [0, 255, 1]),
        (999_999, [9, 8, 7]),
    ];
    let mut upload_message = vec![wire::PIXELS];
    wire::write_pixels(&mut upload_message, &upload);

    json!({
        "hello": { "hex": hex(&wire::hello(70_000, 123_456_789_012, 100)), "id": 70_000, "changed": 123_456_789_012u64, "interval": 100 },
        "ack": { "hex": hex(&wire::ack(300)), "uploads": 300 },
        "roster": { "hex": hex(&wire::roster_parts(&roster[..3])[0]), "visitors": roster_json(&roster[..3]) },
        "ticks": [
            tick_json(&Tick { changed: 1, pixels: &[(337_421, [0x12, 0xab, 0xef])], ..Tick::default() }),
            tick_json(&Tick { cursors: &cursors, ..Tick::default() }),
            tick_json(&Tick { interval: Some(100), changed: 123_456_789_012, roster: &roster, cursors: &cursors, pixels: &upload }),
            tick_json(&Tick { changed: 410, pixels: &stroke, ..Tick::default() }),
        ],
        "upload": { "hex": hex(&upload_message), "pixels": pixels_json(&upload) },
        "cursors": [
            { "hex": "017b2806", "x": 123, "y": 394 },
            { "hex": "01ffff0f", "x": null, "y": null },
        ],
        "profile": { "hex": "0212abef5a6fc3ab", "name": "Zoë", "color": 0x12abef },
    })
}

#[test]
fn the_fixture_shared_with_the_browser_matches_the_encoder() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/wire.json");
    let built = fixture();
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        std::fs::write(path, serde_json::to_string_pretty(&built).unwrap() + "\n").unwrap();
    }
    let mut stored: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();

    // Compressed bytes may change with the compression library, so those ticks only have to decode to the same content.
    for (stored, built) in stored["ticks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(built["ticks"].as_array().unwrap())
    {
        if stored["deflated"] == true {
            let read = wire::read_tick(&unhex(&stored["hex"])).unwrap();
            assert_eq!(read, wire::read_tick(&unhex(&built["hex"])).unwrap());
            stored["hex"] = built["hex"].clone();
        }
    }
    assert_eq!(stored, built);
}

#[test]
fn the_fixture_messages_from_the_browser_are_read_as_expected() {
    let built = fixture();
    let upload = wire::upload_entries(&unhex(&built["upload"]["hex"])[1..]).unwrap();
    // Entries come out color by color.
    assert_eq!(
        upload,
        [
            1, 1, 0, 0, 255, 1, 2, 1, 0, 0, 255, 1, 3, 2, 3, 0, 255, 1, 3, 1, 0, 9, 8, 7, 63, 66, 15, 9, 8, 7
        ]
    );
    assert_eq!(
        wire::read_position(&unhex(&built["cursors"][0]["hex"])[1..]).unwrap(),
        Some((123, 394))
    );
    assert_eq!(
        wire::read_position(&unhex(&built["cursors"][1]["hex"])[1..]).unwrap(),
        None
    );
}
