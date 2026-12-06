import assert from 'node:assert/strict';
import { test } from 'node:test';
import { BrushMotion } from '../public/brush-motion.mjs';

test('ball follows the aim, bounces inside the board, and preserves its color and width', () => {
    const motion = new BrushMotion(1000);
    motion.launch({ x: 978, y: 950 }, { x: 999, y: 980 }, 0x12abef, 20, 0);
    const trail = [];

    for (let now = 33; now < 1500; now += 33) {
        motion.step(now, (from, to, particle) => {
            trail.push(to);
            assert.equal(particle.color, 0x12abef);
            assert.equal(particle.width, 20);
            for (const point of [from, to]) {
                assert.ok(point.x >= 10 && point.x <= 990);
                assert.ok(point.y >= 10 && point.y <= 990);
            }
        });
    }

    assert.ok(trail[0].x > 978);
    assert.ok(trail[0].y > 950);
    assert.ok(trail.some((point, index) => index && point.x < trail[index - 1].x));
    assert.ok(trail.some((point, index) => index && point.y < trail[index - 1].y));
});

test('a dropped ball settles before the lifetime cap; a stalled ball expires after eight seconds', () => {
    const motion = new BrushMotion(1000);
    motion.launch({ x: 413, y: 998 }, { x: 413, y: 998 }, 0, 1, 0);

    for (let now = 33; now < 1000; now += 33) {
        motion.step(now, () => {});
    }

    assert.equal(motion.particles.length, 0);

    motion.launch({ x: 321, y: 178 }, { x: 50, y: 600 }, 0, 1, 100);
    motion.step(8099, () => {});
    assert.equal(motion.particles.length, 1);
    motion.step(8100, () => assert.fail('Expired balls must not paint'));
    assert.equal(motion.particles.length, 0);
});

test('active effects are bounded, can be stopped, and accept new launches afterward', () => {
    const motion = new BrushMotion(1000);
    const launch = () => motion.launch({ x: 200, y: 300 }, { x: 999, y: 0 }, 0, 1, 0);

    for (let i = 0; i < 12; i++) {
        assert.equal(launch(), true);
    }

    assert.equal(launch(), false);
    assert.equal(motion.particles.length, 12);
    motion.step(50, (from, to) => {
        assert.ok(Math.hypot(to.x - from.x, to.y - from.y) <= 32);
    });
    motion.clear();
    motion.step(33, () => assert.fail('Stopped effects must not paint'));
    assert.equal(launch(), true);
});
