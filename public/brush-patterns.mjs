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
