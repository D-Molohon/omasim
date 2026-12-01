// @name Conduits
// @description Glowing pipes grow through the dark, turning at right angles, then scatter into sparks to make room for more.
// @author D-Molohon
// @count 80000
// @physics glide
// @spin 6.9
// @bloom 0.9 0.45 0.15
// @distance 76
// @height 38
// @param pipes 24

function hash(n) {
  const s = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return s - Math.floor(s);
}

const pipes = Math.max(1, Math.floor(param("pipes", 24)));  // Pipes: 1 to 40
const cycle = 45;     // seconds from empty to the next empty
const grow = 38;      // seconds the pipes grow for
const speed = 0.8;    // grid cells a second
const half = 4;       // grid cells from the middle to each wall
const gap = 0.5;      // the least distance between two pipes' centre lines
const radius = 0.03;  // a pipe's radius (its particles, 0.21 to 0.3 across, make it a solid line)
const ball = 0.12;    // a joint's radius
// Drawn, a pipe is at most 0.18 either side of its centre line and a joint 0.27, so even
// the closest pass leaves dark between them.

// No two pipes ever touch. Each runs on its own copy of the grid, shifted by a different
// multiple of the gap on each axis: every point of a pipe has at least two coordinates
// on its own grid's shifts (all three at a turn), and two pipes whose shifts differ on
// every axis can't share a point, nor come closer than the gap. The grid is as wide as
// there are pipes, so there are enough distinct shifts; they're scrambled (a different
// order on each axis, and every round) so pipes passing close by don't line up. A pipe
// never crosses itself either: it ends where its next stretch would.
const cell = pipes * gap;

function gcd(a, b) {
  let x = a;
  let y = b;
  while (y > 0) {
    const t = x % y;
    x = y;
    y = t;
  }
  return x;
}
function coprime(m) {
  let c = m;
  while (gcd(c, pipes) != 1) c += 1;
  return c;
}

// Each showing starts from its own round, picked by the formation's seed (from the date
// and time it began showing), so the pipes take different paths every time you look. The
// rules hold whatever the round: no two pipes touch, and their turns stay out of step.
const lap = Math.floor(time / cycle);
const local = time - lap * cycle;
const round = lap + Math.floor(seed * 200);
// Each pipe starts at its own moment and grows at its own speed, so their turns never
// fall into step.
function seedOf(q) {
  return round * 97.13 + q * 13.71 + 0.5;
}
function delayOf(q) {
  return hash(seedOf(q) + 20) * 3.75;
}
function paceOf(q) {
  return speed * (0.6 + hash(seedOf(q) + 21) * 0.8);
}

// The last few particles make the joints at the pipes' turns. The rest make the tubes,
// shared out in proportion to each pipe's length so every pipe is equally dense (a fast
// pipe grows twice as long as a slow one): no gaps in the lines.
const tubes = Math.floor(count * 0.94);
const joint = i >= tubes;
let p = (i - tubes) % pipes;
let want = 0;
let lengths = 0;
for (let q = 0; q < pipes; q++) lengths += (grow - delayOf(q)) * paceOf(q);
if (!joint) {
  let place = ((i + 0.5) / tubes) * lengths;
  p = pipes - 1;
  for (let q = 0; q < pipes; q++) {
    const l = (grow - delayOf(q)) * paceOf(q);
    if (place < l) {
      p = q;
      break;
    }
    place -= l;
  }
  want = place;
}
// How far apart the tube's particles are, for sizing them so they always overlap.
const spacing = (lengths / tubes) * cell;
const pipeSeed = seedOf(p);
const delay = delayOf(p);
const pace = paceOf(p);
const total = (grow - delay) * pace;
const shown = Math.min(Math.max(local - delay, 0), grow - delay) * pace;
const sx = (((p * coprime(7) + round * 3) % pipes) + 0.5) * gap - cell / 2;
const sy = (((p * coprime(11) + round * 5) % pipes) + 0.5) * gap - cell / 2;
const sz = (((p * coprime(13) + round * 7) % pipes) + 0.5) * gap - cell / 2;
// Each pipe comes in from one face, the pipes spread evenly over all six faces (which
// face goes round each round), and heads inward.
const face = (p + round) % 6;
const inward = face < 3 ? 1 : -1;
const fx = Math.floor(hash(pipeSeed + 1) * (2 * half + 1)) - half;
const fy = Math.floor(hash(pipeSeed + 2) * (2 * half + 1)) - half;
const startX = face % 3 == 0 ? -inward * half : fx;
const startY = face % 3 == 1 ? -inward * half : (face % 3 == 0 ? fx : fy);
const startZ = face % 3 == 2 ? -inward * half : fy;

const turn = 1 + Math.floor(hash(i * 5.31) * 24);

// The pipe's walk, seeded by the pipe and the round, replayed up to this particle's place
// on it. The points it passes through are marked as it goes, so each new stretch can be
// checked against all of the pipe's own earlier ones: it takes the first way that's clear (the preferred one,
// then the other turns), and only ends where every way is blocked.
// The grid points the pipe has passed through, 24 to a number (9 x 9 x 9 points fit in 31).
const span = 2 * half + 1;
let seen = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
function bit(n) {
  return Math.pow(2, n);
}
let x = startX;
let y = startY;
let z = startZ;
let axis = face % 3;
let arc = 0;
let end = total;
let cx = x;
let cy = y;
let cz = z;
let along = axis;
let reached = false;
let placed = false;
let back = -1;   // the direction (0 to 5: axis, +3 forwards) of the stretch before last
let last = -1;   // and of the last one
for (let seg = 0; seg < 31; seg++) {
  if (seg == 0) {
    const s0 = ((x + half) * span + (y + half)) * span + (z + half);
    seen[Math.floor(s0 / 24)] += bit(s0 % 24);
  }
  // The preferred way: at any moment the pipes' preferred directions are spread evenly
  // over the six, so few run alongside each other the same way; every few seconds the
  // whole spread turns by a random step. The moment is this turn's own time in the round.
  let pax = face % 3;
  let pd = inward;
  if (seg > 0) {
    const phase = Math.floor((delay + arc / pace) / 2);
    const spin = Math.floor(hash(phase * 7.13 + round * 3.1) * 6);
    // (Pipes six apart share a face: each group of six is shifted one along.)
    const want6 = (p * 5 + Math.floor(p / 6) + spin) % 6;
    pax = want6 % 3;
    pd = want6 < 3 ? 1 : -1;
    // Always a new axis.
    if (pax == axis) pax = (axis + 1 + (p + seg) % 2) % 3;
    // Never doubling back the way the pipe went two stretches ago.
    if (back >= 0 && pax == back % 3 && pd != (back < 3 ? 1 : -1)) pd = -pd;
  }
  const other = 3 - axis - pax;
  const want_len = 1 + Math.floor(hash(pipeSeed + seg * 5.93 + 3) * 2);
  let ax = -1;
  let d = 0;
  let len = 0;
  for (let c = 0; c < 4; c++) {
    if (seg == 0 && c > 0) break;
    // The preferred way, then the other turn (towards the middle first), then the
    // preferred axis the other way.
    let cax = pax;
    let cd = pd;
    if (c == 1 || c == 2) {
      cax = other;
      const o = other == 0 ? x : (other == 1 ? y : z);
      cd = (o > 0 ? -1 : 1) * (c == 1 ? 1 : -1);
    } else if (c == 3) {
      cd = -pd;
    }
    const pos = cax == 0 ? x : (cax == 1 ? y : z);
    const room = cd > 0 ? half - pos : pos + half;
    if (room < 1) continue;
    const clen = Math.min(want_len, room);
    let clear = true;
    for (let m = 1; m <= clen; m++) {
      const n = ((x + (cax == 0 ? cd * m : 0) + half) * span + (y + (cax == 1 ? cd * m : 0) + half)) * span
        + (z + (cax == 2 ? cd * m : 0) + half);
      if (Math.floor(seen[Math.floor(n / 24)] / bit(n % 24)) % 2 == 1) {
        clear = false;
        break;
      }
    }
    if (clear) {
      ax = cax;
      d = cd;
      len = clen;
      break;
    }
  }
  if (ax < 0) {
    // Boxed in: the pipe ends at this corner, and the particles still to come wait there.
    end = arc;
    if (!joint) {
      cx = x;
      cy = y;
      cz = z;
      reached = false;
      placed = true;
    }
    break;
  }
  if (joint) {
    if (seg == turn) {
      cx = x;
      cy = y;
      cz = z;
      reached = arc <= shown;
      placed = true;
      break;
    }
  } else if (want <= arc + len) {
    // Placed at its own spot on the pipe from the start of the round, drawn once the pipe
    // gets there: waiting at the tip instead, it would trail it and cut across corners.
    const t = want - arc;
    cx = x + (ax == 0 ? d * t : 0);
    cy = y + (ax == 1 ? d * t : 0);
    cz = z + (ax == 2 ? d * t : 0);
    along = ax;
    reached = want <= shown;
    placed = true;
    break;
  }
  for (let m = 1; m <= len; m++) {
    const n = ((x + (ax == 0 ? d * m : 0) + half) * span + (y + (ax == 1 ? d * m : 0) + half)) * span
      + (z + (ax == 2 ? d * m : 0) + half);
    seen[Math.floor(n / 24)] += bit(n % 24);
  }
  if (ax == 0) x += d * len;
  else if (ax == 1) y += d * len;
  else z += d * len;
  axis = ax;
  arc += len;
  back = last;
  last = ax + (d > 0 ? 3 : 0);
}
// A joint the pipe never got to (it ended first) isn't drawn.
if (!placed) reached = false;
const at = Math.min(want, end);

// Around the tube (or over the joint's ball), and which way that faces, for the light.
let nx = 0;
let ny = 0;
let nz = 0;
if (joint) {
  const u = hash(i * 1.93) * 2 - 1;
  const a = hash(i * 2.71) * Math.PI * 2;
  const s = Math.sqrt(1 - u * u);
  nx = s * Math.cos(a);
  ny = u;
  nz = s * Math.sin(a);
} else {
  const a = hash(i * 1.31) * Math.PI * 2;
  const c = Math.cos(a);
  const s = Math.sin(a);
  if (along == 0) { ny = c; nz = s; }
  else if (along == 1) { nx = c; nz = s; }
  else { nx = c; ny = s; }
}
const r = joint ? ball : radius;
let px = cx * cell + sx + nx * r;
let py = cy * cell + sy + ny * r;
let pz = cz * cell + sz + nz * r;

// After growing, the pipes hold a moment, then scatter outward and fade.
const fade = Math.min(Math.max((local - grow - 1.5) / (cycle - grow - 1.5), 0), 1);
const burst = fade * fade * 18;
px += (hash(i * 7.7) - 0.5) * burst + nx * burst * 0.6;
py += (hash(i * 8.3) - 0.5) * burst + ny * burst * 0.6;
pz += (hash(i * 9.1) - 0.5) * burst + nz * burst * 0.6;
target.set(px, py, pz);

// Light from above and to one side. Each pipe takes a colour from anywhere on the wheel,
// spread so neighbours differ (the golden ratio), and drifts through the hues along its
// length; the seed sets where the colours start, and each round turns them. One showing
// in twenty, every pipe is the same colour instead.
const single = hash(seed * 57.31 + 1.7) < 0.05;
const spread = single ? 0 : p * 0.618034 + (hash(pipeSeed + 9) - 0.5) * 0.2;
const base = hash(seed * 91.73 + 2.9) + hash(round * 3.3 + 9) + spread;
const drift = single ? 0 : (hash(pipeSeed + 10) - 0.5) * 0.7;
const hue = base + drift * (at / total);
const vivid = 0.55 + hash(seed * 13.17 + 5.3) * 0.15;
const sat = single ? vivid + 0.2 : vivid + hash(pipeSeed + 11) * (1 - vivid);
// Each axis its own shade, as if lit from above and to one side, so turns read in depth;
// the joints catch the light.
const light = joint ? 0.62 : (along == 1 ? 0.58 : (along == 0 ? 0.46 : 0.36));
// Discs 0.3 x size across: at least 0.21, and wider when the particles are fewer (a lower
// particle share), up to 0.3, past which pipes passing close would seem to touch.
const disc = Math.min(Math.max(0.7, spacing * 1.45 / 0.3), 1.0);
size(reached ? disc * (1 - fade * 0.7) : 0);
color.setHSL(hue - Math.floor(hue), sat, light * (1 - fade));
