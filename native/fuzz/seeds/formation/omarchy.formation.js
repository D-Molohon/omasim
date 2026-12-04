// @name Omarchy
// @description The Omarchy wordmark in neon green, turning slowly and pulsing, folds into the Omarchy icon and back.
// @author D-Molohon
// @count 36000
// @physics glide
// @spin off
// @bloom 0.8 0.45 0.12
// @distance 56
// @height 6
// @jitter 0.5

function hash(n) {
  const s = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return s - Math.floor(s);
}
function ease(t) {
  const c = Math.min(Math.max(t, 0), 1);
  return c * c * (3 - 2 * c);
}

// Each shape as rectangles (left, bottom, width, height) in world units, centred, with
// the share of the shape's area up to and including each one, for picking a rectangle in
// proportion to its size so the particles fill the shape evenly. The wordmark is the word
// drawn in the Omarchy font; the icon is the one fastfetch shows.
const word = [-18.568, -6.716, 2.37, 13.432, -30.42, 4.346, 3.951, 1.58, -21.728, 4.346, 3.16, 1.58, -16.198, 4.346, 3.16, 1.58, -8.296, 4.346, 5.531, 1.58, 0.395, 4.346, 5.531, 1.58, 9.086, 4.346, 5.531, 1.58, 17.778, -6.716, 0.79, 12.642, 20.938, -6.716, 0.79, 12.642, 26.469, -1.185, 0.79, 7.111, 29.63, -6.716, 0.79, 12.642, -31.21, -5.926, 0.79, 11.062, -26.469, -5.926, 0.79, 11.062, -22.519, -5.926, 0.79, 11.062, -13.037, -5.926, 0.79, 11.062, -9.086, -6.716, 0.79, 11.852, -0.395, -8.296, 0.79, 13.432, 8.296, -6.716, 0.79, 11.852, 16.988, -6.716, 0.79, 11.852, 21.728, -5.926, 0.79, 11.062, 25.679, -1.185, 0.79, 6.321, 30.42, -5.926, 0.79, 11.062, -32.0, -5.136, 0.79, 9.481, -30.42, -6.716, 0.79, 11.062, -27.259, -6.716, 0.79, 11.062, -25.679, -5.136, 0.79, 9.481, -23.309, -5.136, 0.79, 9.481, -21.728, -6.716, 0.79, 11.062, -13.827, -6.716, 0.79, 11.062, -12.247, -5.136, 0.79, 9.481, -9.877, -6.716, 0.79, 11.062, -8.296, -6.716, 0.79, 11.062, -5.136, -5.136, 2.37, 9.481, -1.185, -8.296, 0.79, 12.642, 0.395, -8.296, 0.79, 12.642, 3.556, 0.395, 2.37, 3.951, 7.506, -6.716, 0.79, 11.062, 9.086, -6.716, 0.79, 11.062, 12.247, 2.765, 2.37, 1.58, 16.198, -6.716, 0.79, 11.062, 22.519, -5.136, 0.79, 9.481, 24.889, -1.185, 0.79, 5.531, 31.21, -5.136, 0.79, 9.481, 12.247, 1.975, 1.58, 0.79, 12.247, 1.185, 0.79, 0.79, -10.667, -1.185, 0.79, 1.58, -7.506, -1.185, 2.37, 1.58, -1.975, -1.185, 0.79, 1.58, 1.185, -0.395, 3.951, 0.79, 15.407, -1.185, 0.79, 1.58, 18.568, -1.185, 2.37, 1.58, 23.309, -0.395, 0.79, 0.79, 27.259, -1.185, 2.37, 1.58, 1.185, -1.185, 3.16, 0.79, 14.617, -1.185, 0.79, 0.79, -1.975, -3.556, 0.79, 1.58, 1.185, -3.556, 4.741, 1.58, 12.247, -6.716, 0.79, 4.741, 25.679, -5.926, 1.58, 3.951, 13.037, -5.926, 0.79, 3.16, 24.889, -5.136, 0.79, 2.37, 3.556, -6.716, 2.37, 3.16, 13.827, -5.136, 0.79, 1.58, -29.63, -6.716, 2.37, 1.58, -5.136, -5.926, 1.58, 0.79, 9.877, -6.716, 2.37, 1.58, 27.259, -6.716, 2.37, 1.58, -5.136, -6.716, 0.79, 0.79, 26.469, -6.716, 0.79, 0.79, 3.556, -7.506, 1.58, 0.79, 3.556, -8.296, 0.79, 0.79];
const wordArea = [0.06911, 0.08266, 0.0935, 0.10434, 0.12331, 0.14228, 0.16125, 0.18293, 0.20461, 0.2168, 0.23848, 0.25745, 0.27642, 0.29539, 0.31436, 0.33469, 0.35772, 0.37805, 0.39837, 0.41734, 0.42818, 0.44715, 0.46341, 0.48238, 0.50136, 0.51762, 0.53388, 0.55285, 0.57182, 0.58808, 0.60705, 0.62602, 0.6748, 0.69648, 0.71816, 0.73848, 0.75745, 0.77642, 0.78455, 0.80352, 0.81978, 0.82927, 0.84553, 0.84824, 0.84959, 0.8523, 0.86043, 0.86314, 0.86992, 0.87263, 0.88076, 0.88211, 0.89024, 0.89566, 0.89702, 0.89973, 0.91599, 0.92412, 0.93767, 0.94309, 0.94715, 0.96341, 0.96612, 0.97425, 0.97696, 0.98509, 0.99322, 0.99458, 0.99593, 0.99864, 1.0];
const icon = [-20.769, 16.923, 41.538, 3.077, -20.769, -20.0, 3.077, 36.923, -0.769, 10.769, 3.077, 6.154, 17.692, -20.0, 3.077, 36.923, -14.615, 10.769, 13.846, 3.077, 8.462, 10.769, 6.154, 3.077, -14.615, -13.846, 3.077, 24.615, 11.538, -13.846, 3.077, 24.615, -17.692, -1.538, 3.077, 3.077, -11.538, -13.846, 23.077, 3.077, -0.769, -20.0, 3.077, 6.154, -17.692, -20.0, 16.923, 3.077, 5.385, -20.0, 12.308, 3.077];
const iconArea = [0.16463, 0.31098, 0.33537, 0.48171, 0.53659, 0.56098, 0.65854, 0.7561, 0.76829, 0.85976, 0.88415, 0.95122, 1.0];

const hold = 15;    // seconds each shape sits
const morph = 2.5;  // seconds folding from one into the other
const depth = 1.4;  // how far the slab reaches in front of and behind its face

// A spot in the wordmark and one in the icon for every particle.
const u = (i * 0.6180339887 + hash(i * 0.37) * 0.002) % 1;
let wx = 0;
let wy = 0;
for (let k = 0; k < 71; k++) {
  if (u <= wordArea[k] || k == 71 - 1) {
    wx = word[k * 4] + hash(i * 1.17 + 0.3) * word[k * 4 + 2];
    wy = word[k * 4 + 1] + hash(i * 1.71 + 0.6) * word[k * 4 + 3];
    break;
  }
}
const v = (i * 0.7548776662 + hash(i * 0.53) * 0.002) % 1;
let ix = 0;
let iy = 0;
for (let k = 0; k < 13; k++) {
  if (v <= iconArea[k] || k == 13 - 1) {
    ix = icon[k * 4] + hash(i * 2.13 + 0.1) * icon[k * 4 + 2];
    iy = icon[k * 4 + 1] + hash(i * 2.91 + 0.8) * icon[k * 4 + 3];
    break;
  }
}

// 0 while the wordmark shows, 1 while the icon does.
const loop = 2 * (hold + morph);
const t = time % loop;
// The fold sweeps across from left to right: each particle sets off a little after the
// ones to its left and takes 1.2 s, lifting out of the face on its own arc, so one shape
// unravels into the other rather than both blurring at once.
const lag = Math.min(Math.max((Math.min(wx, ix) + 32) / 64, 0), 1) * (morph - 1.2);
const m = ease((t - hold - lag) / 1.2) - ease((t - 2 * hold - morph - lag) / 1.2);
const lift = Math.sin(m * Math.PI) * (hash(i * 4.4) - 0.5) * 8;
const z = (hash(i * 3.3) * 2 - 1) * depth + lift;
const x = wx + (ix - wx) * m;
const y = wy + (iy - wy) * m;
// Each shape turns once round while it sits, slowly at first and last so it faces the
// front around each fold.
const phase = ((t + morph / 2) % (hold + morph)) / (hold + morph);
const turn = ease(phase) * Math.PI * 2;
target.set(x * Math.cos(turn) + z * Math.sin(turn), y, z * Math.cos(turn) - x * Math.sin(turn));

// Neon green in bands, lightest at the top as in the wordmark, pulsing slowly with a
// wave of light running across.
const top = 7.506 + (20.0 - 7.506) * m;
const bottom = -5.926 + (-20.0 - -5.926) * m;
const band = Math.floor(Math.min(Math.max((top - y) / (top - bottom), 0), 0.999) * 5);
const shade = 0.56 - band * 0.075;
const pulse = 0.78 + 0.22 * Math.sin(time * 2.4) + 0.1 * Math.sin(x * 0.12 - time * 1.7);
size(0.6);
color.setHSL(0.32, 1, shade * pulse);
