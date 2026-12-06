export class BrushMotion {
    constructor(size) {
        this.size = size;
        this.particles = [];
    }

    launch(start, end, color, width, now) {
        if (this.particles.length >= 12) {
            return false;
        }

        let vx = (end.x - start.x) * 3;
        let vy = (end.y - start.y) * 3;
        const speed = Math.hypot(vx, vy);

        if (speed > 600) {
            vx *= 600 / speed;
            vy *= 600 / speed;
        }

        const min = Math.floor(width / 2);
        const max = this.size - width + min;

        this.particles.push({
            color, width, vx, vy, min, max,
            x: Math.max(min, Math.min(max, start.x)),
            y: Math.max(min, Math.min(max, start.y)),
            born: now,
            last: now,
        });

        return true;
    }

    step(now, plot) {
        this.particles = this.particles.filter(particle => {
            const age = (now - particle.born) / 1000;

            if (age >= 8) {
                return false;
            }

            const dt = Math.min(0.05, Math.max(0, (now - particle.last) / 1000));
            particle.last = now;
            const from = { x: Math.floor(particle.x), y: Math.floor(particle.y) };

            particle.vy += 480 * dt;
            particle.vx *= Math.exp(-0.5 * dt);
            particle.x += particle.vx * dt;
            particle.y += particle.vy * dt;

            const outside = particle.x < particle.min || particle.x > particle.max
                || particle.y < particle.min || particle.y > particle.max;
            let resting = false;

            if (outside) {
                if (particle.x < particle.min || particle.x > particle.max) {
                    particle.vx *= -0.65;
                }

                if (particle.y < particle.min || particle.y > particle.max) {
                    particle.vy *= -0.65;
                }

                if (particle.y > particle.max) {
                    particle.vx *= 0.72;
                    resting = Math.abs(particle.vy) < 45 && Math.abs(particle.vx) < 18;
                }

                particle.x = Math.max(particle.min, Math.min(particle.max, particle.x));
                particle.y = Math.max(particle.min, Math.min(particle.max, particle.y));
            }

            plot(from, { x: Math.floor(particle.x), y: Math.floor(particle.y) }, particle);

            return !resting;
        });
    }

    clear() {
        this.particles.length = 0;
    }
}
