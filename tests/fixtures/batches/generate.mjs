// Writes one tick of changed pixels per file, as sorted six-byte entries: a three-byte
// little-endian index, then RGB. Run `node tests/fixtures/batches/generate.mjs` to regenerate.
import { writeFileSync } from 'node:fs';
import { BrushMotion } from '../../../public/brush-motion.mjs';
import { patternPoints, rainbowColor, smudge, smudgeDisc } from '../../../public/brush-patterns.mjs';

const size = 1000;
const palette = [
    0xffffff, 0xe4e4e4, 0x888888, 0x222222, 0xffa7d1, 0xe50000, 0xe59500, 0xa06a42,
    0xe5d900, 0x94e044, 0x02be01, 0x00d3dd, 0x0083c7, 0x0000ea, 0xcf6ee4, 0x820080,
];

function seeded(seed) {
    return () => {
        seed = (seed + 0x6d2b79f5) | 0;
        let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
        t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
}

const random = seeded(20261208);
const between = (min, max) => min + Math.floor(random() * (max - min));
const anyColor = () => (random() < 0.5 ? palette[between(0, 16)] : between(0, 1 << 24));
const valid = (p) => p.x >= 0 && p.y >= 0 && p.x < size && p.y < size;

// The board and the helpers below mirror `paint`, `stamp` and `line` in canvas.html.
const board = new Uint32Array(size * size).fill(0xffffff);
let pending = new Map();

function paint(p, color) {
    if (!valid(p)) return;
    const index = p.y * size + p.x;
    if (board[index] === color) return;
    board[index] = color;
    pending.set(index, color);
}

function stamp(p, width, plot) {
    const left = p.x - Math.floor(width / 2);
    const top = p.y - Math.floor(width / 2);
    for (let y = Math.max(0, top); y < Math.min(size, top + width); y++) {
        for (let x = Math.max(0, left); x < Math.min(size, left + width); x++) plot({ x, y });
    }
}

function line(a, b, plot) {
    let { x, y } = a;
    const dx = Math.abs(b.x - x);
    const dy = -Math.abs(b.y - y);
    const sx = x < b.x ? 1 : -1;
    const sy = y < b.y ? 1 : -1;
    let error = dx + dy;
    for (;;) {
        plot({ x, y });
        if (x === b.x && y === b.y) break;
        const twice = 2 * error;
        if (twice >= dy) {
            error += dy;
            x += sx;
        }
        if (twice <= dx) {
            error += dx;
            y += sy;
        }
    }
}

// A pointer moves about this far between two 25 ms broadcasts.
function segment(length = 24) {
    const start = { x: between(60, size - 60), y: between(60, size - 60) };
    const angle = random() * Math.PI * 2;
    return [start, { x: Math.round(start.x + Math.cos(angle) * length), y: Math.round(start.y + Math.sin(angle) * length) }];
}

const tools = {
    thin: ([a, b]) => {
        const color = anyColor();
        line(a, b, (p) => paint(p, color));
    },
    wide: ([a, b]) => {
        const color = anyColor();
        line(a, b, (p) => stamp(p, 10, (pixel) => paint(pixel, color)));
    },
    rainbowRadial: ([a, b]) => {
        let distance = between(0, 144);
        let last = a;
        line(a, b, (p) => {
            distance += Math.hypot(p.x - last.x, p.y - last.y);
            last = p;
            const color = rainbowColor(distance);
            stamp(p, 10, (pixel) => {
                for (const copy of patternPoints('radial', pixel, size)) paint(copy, color);
            });
        });
    },
    smudge: ([a, b]) => {
        const disc = smudgeDisc(30);
        const carried = new Array(disc.length).fill(-1);
        const read = (p) => (valid(p) ? board[p.y * size + p.x] : -1);
        // A stroke carries colors from its earlier dabs, so start it before the recorded tick.
        const before = { x: 2 * a.x - b.x, y: 2 * a.y - b.y };
        const kept = pending;
        pending = new Map();
        line(before, a, (p) => smudge(p, disc, carried, read, paint, random));
        pending = kept;
        line(a, b, (p) => smudge(p, disc, carried, read, paint, random));
    },
    motion: () => {
        const motion = new BrushMotion(size);
        for (let i = 0; i < 12; i++) {
            const start = { x: between(100, 900), y: between(100, 600) };
            motion.launch(start, { x: start.x + between(-200, 200), y: start.y + between(-200, 200) }, anyColor(), 10, 0);
        }
        const step = (now) => motion.step(now, (from, to, particle) => {
            line(from, to, (p) => stamp(p, particle.width, (pixel) => paint(pixel, particle.color)));
        });
        const kept = pending;
        pending = new Map();
        for (let now = 33; now < 330; now += 33) step(now);
        pending = kept;
        step(330);
    },
};

// Earlier strokes give the smudge tool colors to pick up.
for (let i = 0; i < 600; i++) tools.wide(segment(between(20, 200)));

function tick(name, draw) {
    pending = new Map();
    draw();
    const entries = [...pending].sort(([a], [b]) => a - b);
    const bytes = new Uint8Array(entries.length * 6);
    entries.forEach(([index, color], i) => {
        bytes.set([index & 255, (index >> 8) & 255, index >> 16, color >> 16, (color >> 8) & 255, color & 255], i * 6);
    });
    writeFileSync(new URL(`${name}.bin`, import.meta.url), bytes);
    console.log(`${name}: ${entries.length} pixels, ${new Set(pending.values()).size} colors`);
}

tick('single-pixel', () => paint({ x: 421, y: 337 }, 0x12abef));
tick('thin-line', () => tools.thin(segment()));
tick('wide-brush', () => tools.wide(segment()));
tick('rainbow-radial', () => tools.rainbowRadial(segment()));
tick('smudge', () => tools.smudge(segment()));
tick('motion', () => tools.motion());
tick('fifty-users', () => {
    const mix = [tools.thin, tools.wide, tools.wide, tools.rainbowRadial, tools.smudge];
    for (let user = 0; user < 50; user++) mix[between(0, mix.length)](segment());
});
