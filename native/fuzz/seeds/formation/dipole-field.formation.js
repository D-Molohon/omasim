// @name Dipole Field
// @description A star's magnetic field: loops arching pole to pole with charge streaming along them, and auroral ovals at the poles.
// @author D-Molohon
// @count 22000
// @physics elastic
// @stiffness 5
// @damping 0.14
// @spin 0.3
// @bloom 1.0 0.45 0.1
// @distance 72
// @height 22
// @param flow 1

function hash(n) {
  const s = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return s - Math.floor(s);
}

const flow = param("flow", 1);  // Flow: 0 to 3
const core = 6;
let x = 0;
let y = 0;
let z = 0;
const kind = i / count;
if (kind < 0.08) {
  // The star.
  const u = hash(i * 1.3) * 2 - 1;
  const th = hash(i * 2.1) * Math.PI * 2;
  const r = core * Math.pow(hash(i * 3.7), 0.4);
  const sq = Math.sqrt(1 - u * u);
  x = Math.cos(th) * sq * r; y = u * r; z = Math.sin(th) * sq * r;
  color.setHSL(0.07, 0.95, 0.6 + 0.15 * Math.sin(time * 3 + i));
} else if (kind < 0.16) {
  // Auroral ovals where the middle shell of loops meets the star.
  const north = i % 2 == 0 ? 1 : -1;
  const L = 24;
  const s0 = Math.asin(Math.sqrt(core / L));
  const ph = hash(i * 4.3) * Math.PI * 2;
  const r = core + 0.3 + hash(i * 5.1) * 0.8;
  x = Math.cos(ph) * Math.sin(s0) * r; y = Math.cos(s0) * r * north; z = Math.sin(ph) * Math.sin(s0) * r;
  color.setHSL(0.38, 0.9, 0.5 + 0.2 * Math.sin(ph * 6 - time * 2));
} else {
  // Field lines r = L sin²θ, in 14 planes around the axis, four shells deep.
  const shell = i % 4;
  const L = 12 + shell * 10 + hash(i * 6.7) * 2;
  const ph = Math.floor(hash(i * 2.3) * 14) / 14 * Math.PI * 2 + hash(i * 8.1) * 0.05;
  const s0 = Math.asin(Math.sqrt(core / L));
  // Charge streams from the north footpoint to the south, slower on the long outer loops.
  const along = (hash(i * 3.9) + time * flow * 4 / L) % 1;
  const s = s0 + along * (Math.PI - 2 * s0);
  const r = L * Math.sin(s) * Math.sin(s);
  x = r * Math.sin(s) * Math.cos(ph); y = r * Math.cos(s); z = r * Math.sin(s) * Math.sin(ph);
  // Brightest where the loops crowd in near the star.
  const bright = Math.pow(core / Math.max(r, core), 0.6);
  color.setHSL(0.52 + shell * 0.09, 0.85, 0.2 + bright * 0.45);
}
// The field's axis leans 20° and slowly precesses.
const tilt = 0.35;
const y1 = y * Math.cos(tilt) - x * Math.sin(tilt);
const x1 = y * Math.sin(tilt) + x * Math.cos(tilt);
const pr = time * 0.1;
target.set(x1 * Math.cos(pr) - z * Math.sin(pr), y1, x1 * Math.sin(pr) + z * Math.cos(pr));
