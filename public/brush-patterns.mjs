export function patternPoints(kind, { x, y }, size) {
    const edge = size - 1;

    if (kind === 'mirror') {
        return [{ x, y }, { x: edge - x, y }];
    }

    if (kind === 'radial') {
        return [
            { x, y }, { x: edge - x, y },
            { x, y: edge - y }, { x: edge - x, y: edge - y },
            { x: y, y: x }, { x: edge - y, y: x },
            { x: y, y: edge - x }, { x: edge - y, y: edge - x },
        ];
    }

    return [{ x, y }];
}

export function rainbowColor(distance) {
    const colors = [0xff0000, 0xffff00, 0x00ff00, 0x00ffff, 0x0000ff, 0xff00ff];
    const phase = (distance / 24) % colors.length;
    const index = Math.floor(phase);
    const start = colors[index];
    const end = colors[(index + 1) % colors.length];
    let color = 0;

    for (const shift of [16, 8, 0]) {
        const from = (start >> shift) & 255;
        const to = (end >> shift) & 255;
        color |= Math.round(from + (to - from) * (phase - index)) << shift;
    }

    return color;
}

export function smudgeDisc(width, strength = 0.6) {
    const half = Math.floor(width / 2);
    const center = (width - 1) / 2;
    const radius = width / 2;
    const disc = [];

    for (let y = 0; y < width; y++) {
        for (let x = 0; x < width; x++) {
            const distance = Math.hypot(x - center, y - center);

            if (distance * distance <= radius * radius - 0.25 + 1e-9) {
                // Pixels near the rim change less often, so each dab keeps a soft, dithered edge.
                const chance = strength * Math.min(1, 1.6 - distance / radius);
                disc.push({ dx: x - half, dy: y - half, chance });
            }
        }
    }

    return disc;
}

export function smudge(point, disc, carried, read, write, random = Math.random) {
    disc.forEach(({ dx, dy, chance }, i) => {
        const pixel = { x: point.x + dx, y: point.y + dy };
        const under = read(pixel);

        if (under < 0) {
            return;
        }

        if (carried[i] >= 0 && random() < chance) {
            write(pixel, carried[i]);
        } else {
            carried[i] = under;
        }
    });
}
