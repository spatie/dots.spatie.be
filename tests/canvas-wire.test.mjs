import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
    cursorMessage, inflate, isDeflated, NO_POSITION, pixelMessage, profileMessage, readAck, readHello, readRoster,
    readTick,
} from '../public/canvas-wire.mjs';

// The Rust test in tests/wire.rs keeps this file in step with the server's encoder.
const fixture = JSON.parse(readFileSync(new URL('./fixtures/wire.json', import.meta.url)));
const bytes = (hex) => Uint8Array.from(hex.match(/../g), (byte) => parseInt(byte, 16));
const hex = (message) => [...message].map((byte) => byte.toString(16).padStart(2, '0')).join('');

async function tick(message, pixels = 1_000_000) {
    const body = isDeflated(message) ? await inflate([message.subarray(2)], 'deflate-raw') : message.subarray(2);
    const read = { roster: [], cursors: [], pixels: [] };
    const header = readTick(message[1], body, {
        roster: (id, profile) => read.roster.push([id, profile]),
        cursor: (id, x, y) => read.cursors.push([id, x, y]),
        pixel: (index, color) => read.pixels.push([index, color]),
        pixels,
    });

    // Pixels arrive color by color; the fixture lists them by index.
    read.pixels.sort((a, b) => a[0] - b[0]);

    return { ...header, ...read };
}

test('server messages decode to the content the server encoded', async () => {
    assert.deepEqual(readHello(bytes(fixture.hello.hex)), {
        id: fixture.hello.id, changed: fixture.hello.changed, interval: fixture.hello.interval,
    });
    assert.equal(readAck(bytes(fixture.ack.hex)), fixture.ack.uploads);

    const visitors = [];
    readRoster(bytes(fixture.roster.hex).subarray(1), (id, profile) => visitors.push([id, profile]));
    assert.deepEqual(visitors, fixture.roster.visitors);

    // Both the plain and the compressed path are covered.
    assert.deepEqual(new Set(fixture.ticks.map((expected) => expected.deflated)), new Set([false, true]));

    for (const { hex: message, deflated, ...expected } of fixture.ticks) {
        assert.deepEqual(await tick(bytes(message)), expected);
    }
});

test('browser messages match the bytes the server reads', () => {
    assert.equal(hex(pixelMessage(fixture.upload.pixels)), fixture.upload.hex);

    for (const { hex: message, x, y } of fixture.cursors) {
        assert.equal(hex(cursorMessage(x === null ? NO_POSITION : x | (y << 10))), message);
    }

    assert.equal(hex(profileMessage(fixture.profile.name, fixture.profile.color)), fixture.profile.hex);
});

test('a full upload of unrelated pixels stays below the server limit of 12 KiB', () => {
    const noise = Array.from({ length: 1024 }, (_, i) => [i * 900, (i * 2654435761) % 0x1000000]);
    assert.ok(pixelMessage(noise).length < 12 * 1024);
});

test('damaged ticks throw instead of painting', async () => {
    const good = bytes(fixture.ticks[0].hex);
    await assert.rejects(tick(good.subarray(0, good.length - 1)));
    await assert.rejects(tick(Uint8Array.from([...good, 0])));
    await assert.rejects(tick(good, 337_421));
    await assert.rejects(tick(Uint8Array.from([4, 0, ...new Array(12).fill(0xff)])));
});
