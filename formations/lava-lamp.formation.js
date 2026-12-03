// @name Lava Lamp
// @description Blobs of hot wax rising from a glowing pool, stretching as they climb, cooling and sinking back.
// @author D-Molohon
// @count 22000
// @physics elastic
// @stiffness 3
// @damping 0.2
// @spin 0.12
// @bloom 0.75 0.4 0.18
// @distance 100
// @height 4
// @param blobs 7
// @param pace 1

function hash(n) {
  const s = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return s - Math.floor(s);
}

// The glass: a tapered bullet from the base (y -30) to the cap (y 30), widest low down.
const bottom = -30;
const top = 30;
function glass(y) {
  const t = Math.min(Math.max((y - bottom) / (top - bottom), 0), 1);
  return 12.5 - 6 * t + 1.6 * Math.sin(t * Math.PI);
}

const blobs = Math.floor(param("blobs", 7));  // Blobs of wax: 2 to 12
const pace = param("pace", 1);                // How fast the wax moves: 0.3 to 3
const t = time * pace;
const k = i / count;
const ux = hash(i * 1.3) * 2 - 1;
const th = hash(i * 2.1) * Math.PI * 2;
const sq = Math.sqrt(1 - ux * ux);

if (k < 0.2) {
  // The glass: faint, lit from the lamp below, with a brighter rim at each end.
  const rim = hash(i * 2.9) < 0.18;
  const y = rim ? (hash(i * 7.7) < 0.5 ? bottom : top) : bottom + hash(i * 3.1) * (top - bottom);
  const r = glass(y);
  target.set(Math.cos(th) * r, y, Math.sin(th) * r);
  size(0.6);
  const lit = 1 - (y - bottom) / (top - bottom);
  color.setHSL(0.9, 0.45, (rim ? 0.3 : 0.1) + lit * 0.16);
} else if (k < 0.32) {
  // The metal: a flared base under the glass and a small cap over it.
  const base = hash(i * 4.7) < 0.7;
  const h = hash(i * 3.9);
  const y = base ? bottom - h * 16 : top + h * 9;
  // The base flares out towards the table, with a foot ring at the bottom.
  const r = base ? 11.5 + 4 * h + (h > 0.92 ? 1.2 : 0) : 6.5 - 2.5 * h;
  target.set(Math.cos(th) * r, y, Math.sin(th) * r);
  size(0.7);
  color.setHSL(0.75, 0.12, 0.16 + (base ? 1 - h : h) * 0.14);
} else if (k < 0.42) {
  // The pool of melted wax on the bottom, rippling as the heat rolls through it.
  const a = hash(i * 5.3);
  const rr = Math.sqrt(a) * (glass(bottom) - 0.8);
  const swell = Math.sin(rr * 0.6 - t * 1.3 + th * 2) * 0.8 + Math.sin(th * 3 + t * 0.7) * 0.6;
  const depth = hash(i * 6.7);
  const y = bottom + 0.5 + (2.2 + swell * 0.6) * (1 - depth * depth) * (1 - (rr / 13) * (rr / 13) * 0.5);
  target.set(Math.cos(th) * rr, y, Math.sin(th) * rr);
  color.setHSL(0.04, 0.95, 0.32 + (1 - depth) * 0.14);
} else {
  // A blob: it rises, slows, and sinks again, each on its own slow cycle.
  const b = i % blobs;
  const period = 22 + hash(b * 7.1) * 18;
  const cycle = (t / period + hash(b * 3.3)) % 1;
  const lift = 0.5 - 0.5 * Math.cos(cycle * Math.PI * 2);
  const rb = 2.4 + hash(b * 9.7) * 2.6 + 0.5 * Math.sin(t * 0.3 + b);
  const cy = bottom + 2 + lift * (top - bottom - 6 - rb);
  // Stretched upright while it moves, round while it hangs at the top or bottom.
  const speed = Math.abs(Math.sin(cycle * Math.PI * 2));
  const stretch = 1 + speed * 0.45;
  const room = Math.max(glass(cy) - rb - 0.6, 0);
  const drift = hash(b * 5.9) * Math.PI * 2 + Math.sin(t * 0.05 + b) * 1.2;
  const off = room * (0.3 + 0.6 * hash(b * 2.3));
  const cx = Math.cos(drift) * off;
  const cz = Math.sin(drift) * off;
  // A wobbling surface, mostly a skin, a little filled.
  const wob = 1 + 0.12 * Math.sin(ux * 4 + t * 0.9 + b) * Math.sin(th * 3 - t * 0.6);
  const fill = 0.8 + 0.2 * Math.pow(hash(i * 8.3), 0.3);
  const r = rb * wob * fill;
  let x = cx + Math.cos(th) * sq * r / Math.sqrt(stretch);
  let y = cy + ux * r * stretch;
  let z = cz + Math.sin(th) * sq * r / Math.sqrt(stretch);
  // Never through the glass: squashed against it instead.
  const out = Math.sqrt(x * x + z * z);
  const wall = glass(y) - 0.6;
  if (out > wall) { x *= wall / out; z *= wall / out; }
  target.set(x, Math.max(y, bottom + 0.5), z);
  // Hot and orange low down, cooling to deep red and magenta near the top.
  const height = (cy - bottom) / (top - bottom);
  color.setHSL((0.05 - height * 0.1 + 1) % 1, 0.9, 0.4 - height * 0.1 + (fill - 0.8) * 0.4);
}
