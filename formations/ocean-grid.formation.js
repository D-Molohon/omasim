// @name Ocean Grid
// @description A wide grid of points riding interfering swells, crests catching the light.
// @author D-Molohon
// @count 22500
// @physics glide
// @spin off
// @bloom 0.7 0.4 0.2
// @distance 95
// @height 38
// @param swell 6

const swell = param("swell", 6);  // Swell: 0 to 15
const n = Math.floor(Math.sqrt(count));
const gx = (i % n) / (n - 1) - 0.5;
const gz = Math.floor(i / n) / (n - 1) - 0.5;
const x = gx * 170;
const z = gz * 170;
const t = time * 0.8;
const h = Math.sin(x * 0.06 + t) * 0.5
  + Math.sin(z * 0.05 - t * 1.3) * 0.35
  + Math.sin((x + z) * 0.09 + t * 0.7) * 0.25
  + Math.sin(Math.sqrt(x * x + z * z) * 0.12 - t * 1.8) * 0.3;
target.set(x, h * swell, z);
const crest = Math.max(h, 0);
color.setHSL(0.54 - crest * 0.06, 0.8, 0.28 + crest * 0.42);
