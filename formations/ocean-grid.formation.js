// @name Ocean Grid
// @description A wide grid of points riding a changing sea: swells rise, cross and fade, crests catching the light.
// @author D-Molohon
// @count 90000
// @physics glide
// @spin off
// @bloom 0.7 0.4 0.2
// @distance 95
// @height 38
// @param swell 6
// @param size 340

const swell = param("swell", 6);  // Swell: 0 to 15
// How far the grid reaches each way. Wide enough to fill an ultrawide from up close; the
// dots keep their spacing with the default count (fewer when it's set smaller).
const size = param("size", 340);  // Size: 100 to 600
const n = Math.floor(Math.sqrt(count));
const gx = (i % n) / (n - 1) - 0.5;
const gz = Math.floor(i / n) / (n - 1) - 0.5;
const x = gx * size;
const z = gz * size;
const t = time * 0.8;

function hash(n) {
  const s = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return s - Math.floor(s);
}

// The sea never repeats. It's the sum of a few wave trains, each with its own heading,
// wavelength and height; each rises, swells and fades over `life` seconds, out of step
// with the others, and comes back as a new wave while it's flat. The trains overlap so
// that their swells always add up to the same overall height. Like Conduits, each showing
// starts from its own round, picked by the formation's seed (from the date and time it
// began showing), so the sea is different every time you look.
const waves = 6;     // wave trains at once
const life = 36;     // seconds from a train rising to it being flat again
const wind = hash(seed * 7.31 + 1.7) * Math.PI * 2;  // where most of the waves come from
let h = 0;
for (let k = 0; k < waves; k++) {
  const tk = t + k * life / waves;
  const lap = Math.floor(tk / life);
  const rise = Math.sin((tk - lap * life) / life * Math.PI);
  const q = (lap + Math.floor(seed * 200)) * 97.13 + k * 13.71 + 0.5;
  // Mostly with the wind, sometimes a swell crossing it.
  const heading = wind + (hash(q) - 0.5) * (hash(q + 1) < 0.2 ? 3.4 : 1.4);
  const length = 22 + hash(q + 2) * 70;       // wavelength
  const kw = Math.PI * 2 / length;
  const pace = Math.sqrt(9.8 * kw) * 1.1;     // longer waves travel faster, as at sea
  const height = (0.25 + hash(q + 3) * 0.35) * Math.sqrt(length / 55);
  const along = x * Math.cos(heading) + z * Math.sin(heading);
  h += rise * rise * height * Math.sin(along * kw - t * pace + hash(q + 4) * Math.PI * 2);
}
target.set(x, h * swell, z);
const crest = Math.max(h, 0);
color.setHSL(0.54 - crest * 0.06, 0.8, 0.28 + crest * 0.42);
