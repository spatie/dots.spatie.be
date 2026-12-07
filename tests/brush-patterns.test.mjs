import assert from 'node:assert/strict';
import { test } from 'node:test';
import { patternPoints, rainbowColor, smudge, smudgeDisc } from '../public/brush-patterns.mjs';

test('mirror reflects individual pixels, including even-width strokes, across the board center', () => {
    const painted = new Set();

    for (let y = 68; y < 78; y++) {
        for (let x = 16; x < 26; x++) {
            for (const point of patternPoints('mirror', { x, y }, 100)) {
                painted.add(`${point.x},${point.y}`);
            }
        }
    }

    const expected = new Set();

    for (let y = 68; y < 78; y++) {
        for (const left of [16, 74]) {
            for (let x = left; x < left + 10; x++) {
                expected.add(`${x},${y}`);
            }
        }
    }

    assert.deepEqual(painted, expected);
});

test('radial paints eight symmetric positions and keeps corners inside the board', () => {
    const positions = patternPoints('radial', { x: 21, y: 73 }, 100);
    assert.deepEqual(positions, [
        { x: 21, y: 73 }, { x: 78, y: 73 },
        { x: 21, y: 26 }, { x: 78, y: 26 },
        { x: 73, y: 21 }, { x: 26, y: 21 },
        { x: 73, y: 78 }, { x: 26, y: 78 },
    ]);
    assert.deepEqual(new Set(patternPoints('radial', { x: 0, y: 99 }, 100).map(p => `${p.x},${p.y}`)),
        new Set(['0,99', '99,99', '0,0', '99,0']));
    assert.deepEqual(patternPoints('rainbow', { x: 21, y: 73 }, 100), [{ x: 21, y: 73 }]);
});

test('rainbow colors interpolate through the spectrum and repeat after 144 pixels', () => {
    assert.deepEqual([0, 24, 48, 72, 96, 120, 144].map(rainbowColor),
        [0xff0000, 0xffff00, 0x00ff00, 0x00ffff, 0x0000ff, 0xff00ff, 0xff0000]);
    assert.equal(rainbowColor(12), 0xff8000);
    assert.equal(rainbowColor(132), 0xff0080);
    assert.equal(rainbowColor(156), 0xff8000);
});

test('smudge disc stays inside the stroke square, rounds its corners, and softens toward the rim', () => {
    const disc = smudgeDisc(10);
    const cells = new Set(disc.map(({ dx, dy }) => `${dx},${dy}`));

    assert.ok(disc.every(({ dx, dy }) => dx >= -5 && dx <= 4 && dy >= -5 && dy <= 4));
    assert.ok(cells.has('0,-5') && cells.has('-5,-1'));
    assert.ok(!cells.has('-5,-5') && !cells.has('4,4'));
    assert.equal(disc.find(({ dx, dy }) => dx === 0 && dy === 0).chance, 0.6);
    assert.ok(disc.find(({ dx, dy }) => dx === 0 && dy === -5).chance < 0.6);
    assert.deepEqual(smudgeDisc(1), [{ dx: 0, dy: 0, chance: 0.6 }]);
    assert.equal(smudgeDisc(3).length, 9);
});

test('smudge drags picked-up colors along the stroke and skips pixels off the board', () => {
    const row = [0xff0000, 0xffffff, 0xffffff, 0xffffff];
    const read = ({ x }) => (x >= 0 && x < row.length ? row[x] : -1);
    const write = ({ x }, color) => (row[x] = color);
    const disc = smudgeDisc(1);
    const carried = [-1];

    for (const x of [0, 1, 2]) smudge({ x, y: 0 }, disc, carried, read, write, () => 0);
    assert.deepEqual(row, [0xff0000, 0xff0000, 0xff0000, 0xffffff]);

    smudge({ x: 3, y: 0 }, disc, carried, read, write, () => 0.99);
    assert.deepEqual(row, [0xff0000, 0xff0000, 0xff0000, 0xffffff]);
    assert.deepEqual(carried, [0xffffff]);

    smudge({ x: 4, y: 0 }, disc, carried, read, write, () => 0);
    assert.equal(row.length, 4);
});
