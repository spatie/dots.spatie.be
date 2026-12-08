//! The `/ws/v4` wire format. The README's "Binary protocol" section describes it.
//!
//! No message is longer than [`PART`]: a socket's write buffer keeps the size of the largest message
//! it ever sent, so one large message would cost that much memory on every connection.

use std::collections::BTreeMap;
use std::io::Write;

use axum::body::Bytes;
use flate2::{Compression, write::DeflateEncoder};

use super::canvas::SIZE;

pub const PART: usize = 4 * 1024;

pub const HELLO: u8 = 0;
pub const SNAPSHOT_PART: u8 = 1;
pub const SNAPSHOT_END: u8 = 2;
pub const ROSTER: u8 = 3;
pub const TICK: u8 = 4;
pub const ACK: u8 = 5;

pub const PIXELS: u8 = 0;
pub const CURSOR: u8 = 1;
pub const PROFILE: u8 = 2;

pub const DEFAULT_COLOR: u32 = 0xe50000;
/// The most pixels in one upload.
pub const UPLOAD_PIXELS: usize = 1024;

const DEFLATED: u8 = 1;
const INTERVAL: u8 = 2;
const NAME: u8 = 1;
const COLOR: u8 = 2;
const POSITION: u8 = 4;
const LEFT: u8 = 8;
const NO_POSITION: u32 = 0xf_ffff;
// Deflate's own framing makes shorter bodies grow.
const DEFLATE_FROM: usize = 48;
const ROSTER_CHUNK: usize = 64;

pub type Pixel = (u32, [u8; 3]);
pub type Position = Option<(u16, u16)>;
// Each run's start and its length minus one.
type Runs = Vec<(u32, u32)>;

#[derive(Debug, thiserror::Error)]
#[error("The message is not valid")]
pub struct Invalid;

/// A visitor as the roster shows it. `name` is `None` for the default `Player {id}`.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: Option<String>,
    pub color: u32,
    pub position: Position,
}

/// A visitor who joined or changed (`Some`), or left (`None`).
pub type RosterEvent = (u32, Option<Profile>);

#[derive(Clone, Copy, Default)]
pub struct Tick<'a> {
    /// Set when the time between broadcasts changed, in milliseconds.
    pub interval: Option<u32>,
    /// Pixels changed since the previous tick.
    pub changed: u64,
    pub roster: &'a [RosterEvent],
    pub cursors: &'a [(u32, Position)],
    pub pixels: &'a [Pixel],
}

#[derive(Debug, Default, PartialEq)]
pub struct ReadTick {
    pub interval: Option<u32>,
    pub changed: u64,
    pub roster: Vec<RosterEvent>,
    pub cursors: Vec<(u32, Position)>,
    pub pixels: Vec<Pixel>,
}

pub fn hello(visitor: u32, changed: u64, interval: u32) -> Bytes {
    let mut bytes = vec![HELLO];
    write_varint(&mut bytes, u64::from(visitor));
    write_varint(&mut bytes, changed);
    write_varint(&mut bytes, u64::from(interval));
    bytes.into()
}

pub fn ack(uploads: u32) -> Bytes {
    let mut bytes = vec![ACK];
    write_varint(&mut bytes, u64::from(uploads));
    bytes.into()
}

/// Cut a compressed snapshot into messages, of which only the last has the end type.
pub fn snapshot_parts(compressed: &[u8]) -> Vec<Bytes> {
    let mut chunks = compressed.chunks(PART - 1).peekable();
    let mut parts = Vec::with_capacity(compressed.len() / (PART - 1) + 1);
    while let Some(chunk) = chunks.next() {
        let kind = if chunks.peek().is_some() {
            SNAPSHOT_PART
        } else {
            SNAPSHOT_END
        };
        let mut part = Vec::with_capacity(chunk.len() + 1);
        part.push(kind);
        part.extend_from_slice(chunk);
        parts.push(part.into());
    }
    parts
}

/// The whole roster as messages. `visitors` must be sorted by id.
pub fn roster_parts(visitors: &[RosterEvent]) -> Vec<Bytes> {
    visitors
        .chunks(ROSTER_CHUNK)
        .map(|chunk| {
            let mut part = vec![ROSTER];
            write_roster(&mut part, chunk);
            part.into()
        })
        .collect()
}

/// One or more messages that together carry the tick. `roster`, `cursors` and `pixels` must be sorted by id or index.
pub fn tick_frames(tick: &Tick) -> Vec<Bytes> {
    let mut frames = Vec::new();
    let mut roster = tick.roster.chunks(ROSTER_CHUNK);
    let mut head = Tick {
        roster: roster.next().unwrap_or_default(),
        pixels: &[],
        ..*tick
    };
    for chunk in roster {
        frames.push(frame(&head));
        head = Tick {
            roster: chunk,
            ..Tick::default()
        };
    }
    push_pixel_frames(&mut frames, head, tick.pixels);
    frames
}

fn push_pixel_frames(frames: &mut Vec<Bytes>, head: Tick, pixels: &[Pixel]) {
    let message = frame(&Tick { pixels, ..head });
    if message.len() <= PART || pixels.len() < 2 {
        frames.push(message);
        return;
    }
    // Aim below the limit, so the parts rarely need a second split.
    let parts = message.len() / (PART * 3 / 4) + 1;
    let mut head = Some(head);
    for chunk in pixels.chunks(pixels.len().div_ceil(parts)) {
        push_pixel_frames(frames, head.take().unwrap_or_default(), chunk);
    }
}

fn frame(tick: &Tick) -> Bytes {
    let mut body = Vec::with_capacity(32 + tick.cursors.len() * 5 + tick.pixels.len());
    if let Some(interval) = tick.interval {
        write_varint(&mut body, u64::from(interval));
    }
    write_varint(&mut body, tick.changed);
    let mut roster = Vec::new();
    write_roster(&mut roster, tick.roster);
    write_varint(&mut body, roster.len() as u64);
    body.extend_from_slice(&roster);
    write_varint(&mut body, tick.cursors.len() as u64);
    let mut previous = 0;
    for &(id, position) in tick.cursors {
        write_varint(&mut body, u64::from(id - previous));
        body.extend_from_slice(&packed(position));
        previous = id;
    }
    write_pixels(&mut body, tick.pixels);

    let flags = if tick.interval.is_some() { INTERVAL } else { 0 };
    if body.len() >= DEFLATE_FROM {
        let mut encoder = DeflateEncoder::new(vec![TICK, flags | DEFLATED], Compression::default());
        encoder.write_all(&body).expect("Writing to memory cannot fail");
        let deflated = encoder.finish().expect("Writing to memory cannot fail");
        if deflated.len() < body.len() + 2 {
            return deflated.into();
        }
    }
    let mut message = Vec::with_capacity(body.len() + 2);
    message.extend_from_slice(&[TICK, flags]);
    message.extend_from_slice(&body);
    message.into()
}

/// Colors in order of their first pixel, each followed by its runs of neighboring pixels.
/// A run is the distance from the previous run's start and its length minus one.
pub fn write_pixels(bytes: &mut Vec<u8>, pixels: &[Pixel]) {
    if pixels.is_empty() {
        return;
    }
    let mut colors: Vec<([u8; 3], Runs)> = Vec::new();
    let mut slots: BTreeMap<[u8; 3], usize> = BTreeMap::new();
    let mut previous: Option<Pixel> = None;
    for &(index, color) in pixels {
        let slot = *slots.entry(color).or_insert_with(|| {
            colors.push((color, Vec::new()));
            colors.len() - 1
        });
        let runs = &mut colors[slot].1;
        match (previous, runs.last_mut()) {
            (Some((last, last_color)), Some(run)) if last + 1 == index && last_color == color => run.1 += 1,
            _ => runs.push((index, 0)),
        }
        previous = Some((index, color));
    }

    write_varint(bytes, colors.len() as u64);
    let mut first = 0;
    for (color, runs) in colors {
        bytes.extend_from_slice(&color);
        write_varint(bytes, runs.len() as u64);
        let mut start = first;
        first = runs[0].0;
        for (run_start, extra) in runs {
            write_varint(bytes, u64::from(run_start - start));
            write_varint(bytes, u64::from(extra));
            start = run_start;
        }
    }
}

/// Read a pixel section to the end of `reader`, refusing more than `limit` pixels.
pub fn read_pixels(reader: &mut Reader, limit: usize) -> Result<Vec<Pixel>, Invalid> {
    let mut pixels = Vec::new();
    if reader.is_empty() {
        return Ok(pixels);
    }
    let mut first = 0u64;
    for _ in 0..reader.varint()? {
        let rgb: [u8; 3] = reader.take(3)?.try_into().map_err(|_| Invalid)?;
        let mut start = first;
        for run in 0..reader.varint()? {
            start = start.checked_add(reader.varint()?).ok_or(Invalid)?;
            if run == 0 {
                first = start;
            }
            let end = start.checked_add(reader.varint()?).ok_or(Invalid)?;
            if end >= (SIZE * SIZE) as u64 || pixels.len() as u64 + (end - start) >= limit as u64 {
                return Err(Invalid);
            }
            pixels.extend((start..=end).map(|index| (index as u32, rgb)));
        }
    }
    if reader.is_empty() { Ok(pixels) } else { Err(Invalid) }
}

/// Turn an upload's pixel section into six-byte entries: a three-byte little-endian index, then RGB.
pub fn upload_entries(section: &[u8]) -> Result<Vec<u8>, Invalid> {
    let pixels = read_pixels(&mut Reader::new(section), UPLOAD_PIXELS)?;
    if pixels.is_empty() {
        return Err(Invalid);
    }
    let mut entries = Vec::with_capacity(pixels.len() * 6);
    for (index, color) in pixels {
        entries.extend_from_slice(&index.to_le_bytes()[..3]);
        entries.extend_from_slice(&color);
    }
    Ok(entries)
}

/// Read a cursor message's three position bytes.
pub fn read_position(bytes: &[u8]) -> Result<Position, Invalid> {
    let &[low, middle, high] = bytes else {
        return Err(Invalid);
    };
    let packed = u32::from_le_bytes([low, middle, high, 0]);
    if packed == NO_POSITION {
        return Ok(None);
    }
    let (x, y) = (packed & 1023, packed >> 10);
    if x as usize >= SIZE || y as usize >= SIZE {
        return Err(Invalid);
    }
    Ok(Some((x as u16, y as u16)))
}

/// Read one tick message. The server never needs this; tests and the load tool do.
pub fn read_tick(message: &[u8]) -> Result<ReadTick, Invalid> {
    let (&[kind, flags], body) = message.split_first_chunk().ok_or(Invalid)?;
    if kind != TICK {
        return Err(Invalid);
    }
    let inflated;
    let body = if flags & DEFLATED == 0 {
        body
    } else {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::DeflateDecoder::new(body), &mut bytes).map_err(|_| Invalid)?;
        inflated = bytes;
        &inflated
    };
    let mut reader = Reader::new(body);
    let mut tick = ReadTick::default();
    if flags & INTERVAL != 0 {
        tick.interval = Some(reader.varint()? as u32);
    }
    tick.changed = reader.varint()?;
    let roster = reader.varint()? as usize;
    tick.roster = read_roster(reader.take(roster)?)?;
    let mut id = 0;
    for _ in 0..reader.varint()? {
        id += reader.varint()? as u32;
        tick.cursors.push((id, read_position(reader.take(3)?)?));
    }
    tick.pixels = read_pixels(&mut reader, SIZE * SIZE)?;
    Ok(tick)
}

/// Read the entries of a roster message, or of a tick's roster section.
pub fn read_roster(bytes: &[u8]) -> Result<Vec<RosterEvent>, Invalid> {
    let mut reader = Reader::new(bytes);
    let mut events = Vec::new();
    let mut id = 0;
    while !reader.is_empty() {
        id += reader.varint()? as u32;
        let flags = reader.byte()?;
        if flags & LEFT != 0 {
            events.push((id, None));
            continue;
        }
        let name = if flags & NAME == 0 {
            None
        } else {
            let length = usize::from(reader.byte()?);
            Some(String::from_utf8(reader.take(length)?.to_vec()).map_err(|_| Invalid)?)
        };
        let color = if flags & COLOR == 0 {
            DEFAULT_COLOR
        } else {
            let &[red, green, blue] = reader.take(3)? else {
                return Err(Invalid);
            };
            u32::from_be_bytes([0, red, green, blue])
        };
        let position = if flags & POSITION == 0 {
            None
        } else {
            read_position(reader.take(3)?)?
        };
        events.push((id, Some(Profile { name, color, position })));
    }
    Ok(events)
}

fn write_roster(bytes: &mut Vec<u8>, events: &[RosterEvent]) {
    let mut previous = 0;
    for (id, profile) in events {
        write_varint(bytes, u64::from(id - previous));
        previous = *id;
        let Some(profile) = profile else {
            bytes.push(LEFT);
            continue;
        };
        let flags = if profile.name.is_some() { NAME } else { 0 }
            | if profile.color == DEFAULT_COLOR { 0 } else { COLOR }
            | if profile.position.is_some() { POSITION } else { 0 };
        bytes.push(flags);
        if let Some(name) = &profile.name {
            bytes.push(name.len() as u8);
            bytes.extend_from_slice(name.as_bytes());
        }
        if profile.color != DEFAULT_COLOR {
            bytes.extend_from_slice(&profile.color.to_be_bytes()[1..]);
        }
        if profile.position.is_some() {
            bytes.extend_from_slice(&packed(profile.position));
        }
    }
}

// Ten bits each for x and y. All twenty bits set means the cursor is off the board.
fn packed(position: Position) -> [u8; 3] {
    let packed = position.map_or(NO_POSITION, |(x, y)| u32::from(x) | u32::from(y) << 10);
    let [low, middle, high, _] = packed.to_le_bytes();
    [low, middle, high]
}

pub fn write_varint(bytes: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}

pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn byte(&mut self) -> Result<u8, Invalid> {
        Ok(self.take(1)?[0])
    }

    pub fn take(&mut self, length: usize) -> Result<&'a [u8], Invalid> {
        let (taken, rest) = self.bytes.split_at_checked(length).ok_or(Invalid)?;
        self.bytes = rest;
        Ok(taken)
    }

    pub fn varint(&mut self) -> Result<u64, Invalid> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(value);
            }
        }
        Err(Invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(frames: &[Bytes]) -> ReadTick {
        let mut whole = ReadTick::default();
        for frame in frames {
            assert!(frame.len() <= PART);
            let part = read_tick(frame).unwrap();
            whole.interval = whole.interval.or(part.interval);
            whole.changed += part.changed;
            whole.roster.extend(part.roster);
            whole.cursors.extend(part.cursors);
            whole.pixels.extend(part.pixels);
        }
        whole.pixels.sort_unstable();
        whole
    }

    #[test]
    fn a_single_pixel_tick_is_fourteen_bytes() {
        let frames = tick_frames(&Tick {
            changed: 1,
            pixels: &[(337_421, [0x12, 0xab, 0xef])],
            ..Tick::default()
        });
        assert_eq!(
            &frames[0][..],
            &[TICK, 0, 1, 0, 0, 1, 0x12, 0xab, 0xef, 1, 0x8d, 0xcc, 0x14, 0]
        );
    }

    #[test]
    fn a_cursor_move_is_nine_bytes() {
        let frames = tick_frames(&Tick {
            cursors: &[(7, Some((5, 999)))],
            ..Tick::default()
        });
        assert_eq!(&frames[0][..], &[TICK, 0, 0, 0, 1, 7, 5, 0x9c, 0x0f]);
    }

    #[test]
    fn ticks_round_trip_with_every_section() {
        let roster = [
            (
                3,
                Some(Profile {
                    name: Some("Alice".into()),
                    color: 0x12abef,
                    position: Some((0, 999)),
                }),
            ),
            (
                9,
                Some(Profile {
                    name: None,
                    color: DEFAULT_COLOR,
                    position: None,
                }),
            ),
            (4_000_000_000, None),
        ];
        let cursors = [(1, Some((999, 0))), (300, None), (70_000, Some((512, 513)))];
        let pixels = [
            (0, [1, 2, 3]),
            (1, [1, 2, 3]),
            (2, [9, 9, 9]),
            (1000, [1, 2, 3]),
            (999_999, [9, 9, 9]),
        ];
        let read = tick(&tick_frames(&Tick {
            interval: Some(100),
            changed: 123_456_789_012,
            roster: &roster,
            cursors: &cursors,
            pixels: &pixels,
        }));
        assert_eq!(
            read,
            ReadTick {
                interval: Some(100),
                changed: 123_456_789_012,
                roster: roster.to_vec(),
                cursors: cursors.to_vec(),
                pixels: pixels.to_vec(),
            }
        );
    }

    #[test]
    fn large_ticks_split_into_parts_that_lose_nothing() {
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as u8
        };
        let pixels: Vec<Pixel> = (0..60_000)
            .map(|index| (index * 7, [noise(), noise(), noise()]))
            .collect();
        let roster: Vec<RosterEvent> = (1..=500).map(|id| (id, None)).collect();
        let frames = tick_frames(&Tick {
            changed: 60_000,
            roster: &roster,
            pixels: &pixels,
            ..Tick::default()
        });
        assert!(frames.len() > 2);
        let read = tick(&frames);
        assert_eq!((read.changed, read.roster, read.pixels), (60_000, roster, pixels));
    }

    #[test]
    fn rosters_and_snapshots_split_into_parts() {
        let visitors: Vec<RosterEvent> = (1..=1000)
            .map(|id| {
                let profile = Profile {
                    name: (id % 3 == 0).then(|| "é".repeat(24)),
                    color: id,
                    position: Some((1, 2)),
                };
                (id * 5, Some(profile))
            })
            .collect();
        let parts = roster_parts(&visitors);
        assert!(parts.iter().all(|part| part[0] == ROSTER && part.len() <= PART));
        let read: Vec<_> = parts.iter().flat_map(|part| read_roster(&part[1..]).unwrap()).collect();
        assert_eq!(read, visitors);

        let compressed: Vec<u8> = (0..20_000).map(|index| index as u8).collect();
        let parts = snapshot_parts(&compressed);
        assert!(parts.iter().all(|part| part.len() <= PART));
        assert_eq!(parts.iter().map(|part| part[0]).collect::<Vec<_>>(), [1, 1, 1, 1, 2]);
        assert_eq!(
            parts.iter().flat_map(|part| part[1..].to_vec()).collect::<Vec<_>>(),
            compressed
        );
    }

    #[test]
    fn uploads_become_six_byte_entries() {
        let mut section = Vec::new();
        write_pixels(
            &mut section,
            &[(257, [0, 255, 1]), (258, [0, 255, 1]), (197_123, [18, 171, 239])],
        );
        assert_eq!(
            upload_entries(&section).unwrap(),
            [1, 1, 0, 0, 255, 1, 2, 1, 0, 0, 255, 1, 3, 2, 3, 18, 171, 239]
        );
    }

    #[test]
    fn invalid_uploads_are_refused() {
        let one_color = |runs: &[u64]| {
            let mut section = vec![1, 7, 7, 7];
            write_varint(&mut section, runs.len() as u64 / 2);
            runs.iter().for_each(|&value| write_varint(&mut section, value));
            section
        };
        assert!(upload_entries(&one_color(&[999_999, 0])).is_ok());
        assert!(upload_entries(&one_color(&[0, UPLOAD_PIXELS as u64 - 1])).is_ok());
        // Past the board, too many pixels, an overflowing run, truncated, trailing bytes, and empty.
        assert!(upload_entries(&one_color(&[999_999, 1])).is_err());
        assert!(upload_entries(&one_color(&[0, UPLOAD_PIXELS as u64])).is_err());
        assert!(upload_entries(&one_color(&[u64::MAX, 0, 5, 0])).is_err());
        assert!(upload_entries(&one_color(&[0, 0])[..5]).is_err());
        assert!(upload_entries(&[one_color(&[0, 0]), vec![0]].concat()).is_err());
        assert!(upload_entries(&[]).is_err());
        assert!(upload_entries(&[0]).is_err());
        assert!(upload_entries(&[0xff; 64]).is_err());
    }
}
