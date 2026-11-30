// @name Fibonacci Pulse
// @description Points spread evenly over a sphere by the golden angle, breathing in waves.
// @author D-Molohon
// @count 15000
// @physics elastic
// @stiffness 5
// @damping 0.14
// @spin 0.5
// @bloom 0.9 0.4 0.15
// @distance 88
// @height 12

const golden = Math.PI * (3 - Math.sqrt(5));
const y = 1 - (i / (count - 1)) * 2;
const r = Math.sqrt(1 - y * y);
const th = golden * i;
// Two waves: one from the poles, one sweeping around the equator.
const w1 = Math.sin(Math.acos(y) * 6 - time * 2.2);
const w2 = Math.sin(th * 0.002 + y * 3 - time * 1.1);
const radius = 32 + w1 * 2.5 + w2 * 1.5;
target.set(Math.cos(th) * r * radius, y * radius, Math.sin(th) * r * radius);
color.setHSL(0.5 + w1 * 0.08 + y * 0.05, 0.85, 0.45 + Math.max(w1, 0) * 0.25);
