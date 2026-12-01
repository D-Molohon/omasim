// @name Hypernova
// @description A star that keeps erupting: shells of light, a ring and debris rush outward, then it gathers and fires again.
// @author D-Molohon
// @count 24000
// @physics elastic
// @stiffness 6
// @damping 0.16
// @spin 0.2
// @bloom 1.2 0.5 0.08
// @distance 105
// @height 20
// @param period 7

function hash(n) {
  const s = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return s - Math.floor(s);
}

const period = param("period", 7);  // Seconds per burst: 3 to 20
const ux = hash(i * 1.3) * 2 - 1;
const th = hash(i * 2.1) * Math.PI * 2;
const sq = Math.sqrt(1 - ux * ux);
let dx = Math.cos(th) * sq;
let dy = ux;
let dz = Math.sin(th) * sq;
if (i < count * 0.1) {
  // The core: dense, flickering, swelling just before each burst.
  const phase = (time / period) % 1;
  const swell = 1 + Math.pow(phase, 8) * 1.5;
  const r = Math.pow(hash(i * 3.7), 2) * 5 * swell;
  target.set(dx * r, dy * r, dz * r);
  color.setHSL(0.12, 0.9, 0.75 + 0.1 * Math.sin(time * 9 + i));
} else {
  // Two shells, half a burst apart.
  const shell = i % 2;
  const phase = (time / period + shell / 2) % 1;
  const kind = hash(i * 5.9);
  if (kind < 0.18) {
    // An equatorial ring, slightly tilted.
    dy = (hash(i * 6.1) - 0.5) * 0.08;
    const l = Math.sqrt(1 - dy * dy);
    dx = Math.cos(th) * l;
    dz = Math.sin(th) * l;
    const t = 0.35;
    const y2 = dy * Math.cos(t) - dz * Math.sin(t);
    dz = dy * Math.sin(t) + dz * Math.cos(t);
    dy = y2;
  }
  // Fast filaments run ahead of the shell; the rest lag behind it.
  const lead = kind > 0.92 ? 1.35 : 0.8 + hash(i * 7.3) * 0.25;
  const r = 6 + Math.pow(phase, 0.55) * 62 * lead;
  target.set(dx * r, dy * r, dz * r);
  // White-hot at first, cooling through red and magenta to a faint blue.
  const fade = Math.pow(1 - phase, 2);
  const hue = kind < 0.18 ? 0.5 : (0.11 - phase * 0.46 + 1) % 1;
  color.setHSL(hue, 0.35 + phase * 0.6, 0.08 + fade * 0.62);
}
