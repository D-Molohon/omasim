// @name Breathing Lattice
// @description An icosahedral lattice of light lines, a pulse breathing through it from pole to pole.
// @author D-Molohon
// @count 20000
// @physics elastic
// @stiffness 4
// @damping 0.12
// @spin 0.35
// @bloom 0.9 0.4 0.14
// @distance 92
// @height 14
// @param detail 4

function hash(n) {
  const s = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return s - Math.floor(s);
}

// An icosahedron: 12 corners, 20 faces.
const g = 1.618034;
const vx = [-1, 1, -1, 1, 0, 0, 0, 0, g, g, -g, -g];
const vy = [g, g, -g, -g, -1, 1, -1, 1, 0, 0, 0, 0];
const vz = [0, 0, 0, 0, g, g, -g, -g, -1, 1, -1, 1];
const fa = [0, 0, 0, 0, 0, 1, 5, 11, 10, 7, 3, 3, 3, 3, 3, 4, 2, 6, 8, 9];
const fb = [11, 5, 1, 7, 10, 5, 11, 10, 7, 1, 9, 4, 2, 6, 8, 9, 4, 2, 6, 8];
const fc = [5, 1, 7, 10, 11, 9, 4, 2, 6, 8, 4, 2, 6, 8, 9, 5, 11, 10, 7, 1];

const detail = Math.floor(param("detail", 4));  // Detail: 1 to 8
const f = i % 20;
const family = Math.floor(i / 20) % 3;
// A point on one of the face's grid lines (three families, `detail` lines each).
const u = Math.floor(hash(i * 2.7) * (detail + 1)) / detail;
const t = hash(i * 1.3);
let a = u;
let b = (1 - u) * t;
let c = (1 - u) * (1 - t);
if (family == 1) { const s = a; a = b; b = c; c = s; }
if (family == 2) { const s = a; a = c; c = b; b = s; }
const A = fa[f];
const B = fb[f];
const C = fc[f];
let x = a * vx[A] + b * vx[B] + c * vx[C];
let y = a * vy[A] + b * vy[B] + c * vy[C];
let z = a * vz[A] + b * vz[B] + c * vz[C];
const len = Math.sqrt(x * x + y * y + z * z);
x /= len; y /= len; z /= len;
// The breath: a band of light and swelling travelling from the north pole to the south.
const lat = Math.acos(y);
const wave = Math.pow(0.5 + 0.5 * Math.sin(lat * 3 - time * 1.6), 4);
const radius = 32 + wave * 2.5;
target.set(x * radius, y * radius, z * radius);
color.setHSL(0.5 + y * 0.12, 0.8, 0.32 + wave * 0.4);
