// The browser side of the `/ws/v4` wire format. `src/services/wire.rs` is the server side.

export const HELLO = 0;
export const SNAPSHOT_PART = 1;
export const SNAPSHOT_END = 2;
export const ROSTER = 3;
export const TICK = 4;
export const ACK = 5;

export const DEFAULT_COLOR = 0xe50000;
export const NO_POSITION = 0xfffff;
export const UPLOAD_PIXELS = 1024;

const DEFLATED = 1;
const INTERVAL = 2;
const utf8 = new TextDecoder('utf-8', { fatal: true });

function reader(bytes, at = 0) {
    const byte = () => {
        if (at >= bytes.length) {
            throw new Error('Message ends early');
        }

        return bytes[at++];
    };

    return {
        byte,
        done: () => at >= bytes.length,
        take(length) {
            if (at + length > bytes.length) {
                throw new Error('Message ends early');
            }

            at += length;

            return bytes.subarray(at - length, at);
        },
        // Multiplies instead of shifting, because values pass 32 bits.
        varint() {
            let value = 0;

            for (let scale = 1; scale < 2 ** 56; scale *= 128) {
                const next = byte();
                value += (next & 127) * scale;

                if (next < 128) {
                    return value;
                }
            }

            throw new Error('Number is too long');
        },
    };
}

const rgb = ([red, green, blue]) => (red << 16) | (green << 8) | blue;

function position([low, middle, high]) {
    const packed = low | (middle << 8) | (high << 16);

    return packed === NO_POSITION ? [null, null] : [packed & 1023, packed >> 10];
}

function writeVarint(bytes, value) {
    while (value >= 128) {
        bytes.push((value % 128) | 128);
        value = Math.floor(value / 128);
    }

    bytes.push(value);
}

export async function inflate(parts, format) {
    const stream = new Blob(parts).stream().pipeThrough(new DecompressionStream(format));

    return new Uint8Array(await new Response(stream).arrayBuffer());
}

export function readHello(message) {
    const read = reader(message, 1);

    return { id: read.varint(), changed: read.varint(), interval: read.varint() };
}

export function readAck(message) {
    return reader(message, 1).varint();
}

// Calls `visit(id, profile)` for each entry. The profile is null for a visitor who left,
// and its name is null for the default `Player {id}`.
export function readRoster(entries, visit) {
    const read = reader(entries);
    let id = 0;

    while (!read.done()) {
        id += read.varint();
        const flags = read.byte();

        if (flags & 8) {
            visit(id, null);
            continue;
        }

        const name = flags & 1 ? utf8.decode(read.take(read.byte())) : null;
        const color = flags & 2 ? rgb(read.take(3)) : DEFAULT_COLOR;
        const [x, y] = flags & 4 ? position(read.take(3)) : [null, null];
        visit(id, { name, color, x, y });
    }
}

// `body` is the message after its two header bytes, inflated when the DEFLATED flag is set.
// Calls `roster(id, profile)`, `cursor(id, x, y)` and `pixel(index, color)`, and refuses pixels from `pixels` on.
export function readTick(flags, body, { roster, cursor, pixel, pixels }) {
    const read = reader(body);
    const interval = flags & INTERVAL ? read.varint() : null;
    const changed = read.varint();
    readRoster(read.take(read.varint()), roster);
    let id = 0;

    for (let count = read.varint(); count > 0; count--) {
        id += read.varint();
        cursor(id, ...position(read.take(3)));
    }

    if (!read.done()) {
        let first = 0;

        for (let colors = read.varint(); colors > 0; colors--) {
            const color = rgb(read.take(3));
            const runs = read.varint();
            let start = first;

            for (let run = 0; run < runs; run++) {
                start += read.varint();

                if (run === 0) {
                    first = start;
                }

                const end = start + read.varint();

                if (end >= pixels) {
                    throw new Error('Pixel is off the board');
                }

                for (let index = start; index <= end; index++) {
                    pixel(index, color);
                }
            }
        }

        if (!read.done()) {
            throw new Error('Message is too long');
        }
    }

    return { interval, changed };
}

export const isDeflated = (message) => (message[1] & DEFLATED) !== 0;

// `entries` are up to UPLOAD_PIXELS `[index, color]` pairs, sorted by index.
// Colors come in order of their first pixel, each followed by its runs of neighboring pixels:
// the distance from the previous run's start, then the length minus one.
export function pixelMessage(entries) {
    const colors = new Map();
    let last = null;

    for (const [index, color] of entries) {
        let runs = colors.get(color);

        if (!runs) {
            colors.set(color, (runs = []));
        }

        if (last && last[0] + 1 === index && last[1] === color) {
            runs[runs.length - 1][1]++;
        } else {
            runs.push([index, 0]);
        }

        last = [index, color];
    }

    const bytes = [0];
    writeVarint(bytes, colors.size);
    let first = 0;

    for (const [color, runs] of colors) {
        bytes.push(color >> 16, (color >> 8) & 255, color & 255);
        writeVarint(bytes, runs.length);
        let start = first;
        first = runs[0][0];

        for (const [runStart, extra] of runs) {
            writeVarint(bytes, runStart - start);
            writeVarint(bytes, extra);
            start = runStart;
        }
    }

    return new Uint8Array(bytes);
}

// `packed` is `x | y << 10`, or NO_POSITION when the cursor is off the board.
export function cursorMessage(packed) {
    return new Uint8Array([1, packed & 255, (packed >> 8) & 255, packed >> 16]);
}

export function profileMessage(name, color) {
    return new Uint8Array([2, color >> 16, (color >> 8) & 255, color & 255, ...new TextEncoder().encode(name)]);
}
