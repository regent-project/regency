// A take's video → GIF + MP4, each segment between two marks at its own speed.
// Usage: node gif.mjs <take dir> <output name> <mark:speed>...
//   e.g. node gif.mjs ../../target/rec/demo demo start:1 apply:6 done:1 end
// A segment runs from its mark to the next one; the last mark ends the GIF.
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { join } from 'node:path';

const [dir, name, ...spec] = process.argv.slice(2);
const marks = Object.fromEntries(JSON.parse(readFileSync(join(dir, 'marks.json'), 'utf8')));
// the take's main page: the largest video (other pages have their own)
const video = readdirSync(dir).filter((f) => f.endsWith('.webm')).map((f) => join(dir, f))
  .sort((a, b) => statSync(b).size - statSync(a).size)[0];
const points = spec.map((s) => {
  const [mark, speed] = s.split(':');
  if (!(mark in marks)) throw new Error(`no mark ${mark} (have ${Object.keys(marks).join(', ')})`);
  return { at: marks[mark], speed: Number(speed || 1) };
});
const parts = [];
let total = 0;
for (let i = 0; i + 1 < points.length; i++) {
  const { at, speed } = points[i];
  const end = points[i + 1].at;
  parts.push(`[0:v]trim=start=${at.toFixed(3)}:end=${end.toFixed(3)},setpts=(PTS-STARTPTS)/${speed}[s${i}]`);
  total += (end - at) / speed;
}
const n = parts.length;
const joined = `${parts.join(';')};${Array.from({ length: n }, (_, i) => `[s${i}]`).join('')}concat=n=${n}:v=1:a=0[v]`;
console.log(`${video}: ${n} segments, ${total.toFixed(1)} s`);

const mp4 = join(dir, `${name}.mp4`);
const gif = join(dir, `${name}.gif`);
execFileSync('ffmpeg', ['-y', '-loglevel', 'error', '-threads', '2', '-i', video, '-filter_complex',
  `${joined};[v]fps=25,scale=1600:-2:flags=lanczos[o]`, '-map', '[o]',
  '-c:v', 'libx264', '-preset', 'slow', '-crf', '22', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', mp4], { stdio: 'inherit' });
execFileSync('ffmpeg', ['-y', '-loglevel', 'error', '-threads', '2', '-i', mp4, '-filter_complex',
  'fps=12,scale=1600:-1:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle',
  gif], { stdio: 'inherit' });
for (const f of [mp4, gif]) console.log(`${f}: ${(statSync(f).size / 1e6).toFixed(1)} MB`);
