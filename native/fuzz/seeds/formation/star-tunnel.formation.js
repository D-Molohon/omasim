// @name Star Tunnel
// @description Streaks of light rushing past down an endless tunnel.
// @author D-Molohon
// @count 16000
// @physics glide
// @spin off
// @bloom 1.0 0.4 0.1
// @trails 0.75
// @distance 30
// @height 0

function hash(n) {
  const s = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return s - Math.floor(s);
}

const depth = 260;
const a = hash(i) * Math.PI * 2 + time * 0.1;
const r = 18 + hash(i * 1.7) * 40;
const speed = 25 + hash(i * 2.9) * 35;
const z = (hash(i * 4.3) * depth + time * speed) % depth - depth + 25;
target.set(Math.cos(a) * r, Math.sin(a) * r, z);
// Small points: up close they would otherwise fill the screen.
size(0.55);
const near = Math.min(Math.max((z + depth) / depth, 0), 1);
color.setHSL(0.6 - hash(i * 6.1) * 0.15, 0.6, 0.25 + near * 0.55);
