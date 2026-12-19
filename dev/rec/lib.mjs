// Shared helpers of the recording scripts: browser, sign-in, a cursor drawn
// in the page and moved like a hand, marks for the speed-up segments.
import { chromium } from 'playwright-core';
import { readFileSync, writeFileSync, mkdirSync, readdirSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

export const WIDTH = 1600;
export const HEIGHT = 1000;

function chromiumPath() {
  const root = `${homedir()}/.cache/ms-playwright`;
  const dirs = readdirSync(root).filter((d) => d.startsWith('chromium-')).sort();
  if (dirs.length === 0) throw new Error(`no Chromium in ${root}`);
  return join(root, dirs[dirs.length - 1], 'chrome-linux64', 'chrome');
}

export async function open({ url, passwordFile, outDir }) {
  mkdirSync(outDir, { recursive: true });
  const browser = await chromium.launch({ executablePath: chromiumPath() });
  const context = await browser.newContext({
    viewport: { width: WIDTH, height: HEIGHT },
    colorScheme: 'dark',
    // the lab's all-in-one: HTTPS with its own CA (dev/secrets/homelab-ca.pem)
    ignoreHTTPSErrors: true,
    recordVideo: { dir: outDir, size: { width: WIDTH, height: HEIGHT } },
  });
  const started = Date.now();
  const page = await context.newPage();
  await page.addInitScript(() => localStorage.setItem('regency.map.legend', 'folded'));
  // the server's clock, so that "x min ago" is right whatever this machine's clock says
  // through the page: Node's fetch does not know the lab's CA
  const served = Date.parse(
    (await context.request.head(url).catch(() => null))?.headers()['date'] ?? '',
  );
  const skew = Number.isNaN(served) ? 0 : served - Date.now();
  if (Math.abs(skew) > 5000) {
    console.log(`clock: ${Math.round(skew / 1000)} s from the server's, the page uses the server's`);
    await page.addInitScript((offset) => {
      const Real = Date;
      class Shifted extends Real {
        constructor(...args) {
          if (args.length === 0) super(Real.now() + offset);
          else super(...args);
        }
        static now() {
          return Real.now() + offset;
        }
      }
      globalThis.Date = Shifted;
    }, skew);
  }
  const rec = new Recorder(page, started, outDir);
  await page.goto(url);
  await page.getByPlaceholder('Username').fill('admin');
  await page.getByPlaceholder('Password').fill(readFileSync(passwordFile, 'utf8').trim());
  await page.getByRole('button', { name: 'Sign in' }).click();
  return { browser, context, page, rec };
}

export async function close({ browser, context, page, rec }) {
  const video = page.video();
  await context.close();
  await browser.close();
  rec.save();
  const path = await video.path();
  console.log(`video: ${path} (${(statSync(path).size / 1e6).toFixed(1)} MB)`);
  return path;
}

const ease = (t) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);

export class Recorder {
  constructor(page, started, outDir) {
    this.page = page;
    this.started = started;
    this.outDir = outDir;
    this.marks = [];
    this.x = WIDTH / 2;
    this.y = HEIGHT / 2;
  }

  mark(name) {
    const at = (Date.now() - this.started) / 1000;
    this.marks.push([name, at]);
    console.log(`mark ${name} at ${at.toFixed(1)} s`);
  }

  save() {
    writeFileSync(join(this.outDir, 'marks.json'), JSON.stringify(this.marks));
  }

  async cursor() {
    await this.page.evaluate(([x, y]) => {
      if (document.getElementById('rec-cursor')) return;
      const c = document.createElement('div');
      c.id = 'rec-cursor';
      c.innerHTML = '<svg width="22" height="30" viewBox="0 0 22 30"><path d="M1 1 L1 23 L7 17.5 L11 27 L14.5 25.5 L10.5 16.5 L18 16.5 Z" fill="#fff" stroke="#111" stroke-width="1.6" stroke-linejoin="round"/></svg>';
      Object.assign(c.style, {
        position: 'fixed', left: '0', top: '0', zIndex: '2147483647',
        pointerEvents: 'none', transform: `translate(${x}px, ${y}px)`,
        filter: 'drop-shadow(0 1px 2px rgba(0,0,0,.6))', transition: 'none',
      });
      document.body.appendChild(c);
      window.__recCursor = (cx, cy, down) => {
        c.style.transform = `translate(${cx}px, ${cy}px) scale(${down ? 0.85 : 1})`;
      };
    }, [this.x, this.y]);
  }

  async draw(down = false) {
    await this.page.evaluate(([x, y, d]) => window.__recCursor && window.__recCursor(x, y, d), [this.x, this.y, down]);
  }

  // A hand's movement: eased, slightly curved, a small overshoot on long moves.
  async move(x, y, { ms, hold = false } = {}) {
    const fx = this.x;
    const fy = this.y;
    const dist = Math.hypot(x - fx, y - fy);
    if (dist < 1) return;
    const duration = ms ?? Math.min(1100, 280 + dist * 0.75);
    const steps = Math.max(8, Math.round(duration / 16));
    const bend = (Math.random() < 0.5 ? -1 : 1) * Math.min(60, dist * 0.12);
    const nx = -(y - fy) / dist;
    const ny = (x - fx) / dist;
    const over = dist > 250 ? Math.min(14, dist * 0.03) : 0;
    const tx = x + ((x - fx) / dist) * over;
    const ty = y + ((y - fy) / dist) * over;
    const cx = (fx + tx) / 2 + nx * bend;
    const cy = (fy + ty) / 2 + ny * bend;
    for (let i = 1; i <= steps; i++) {
      const t = ease(i / steps);
      const px = (1 - t) * (1 - t) * fx + 2 * (1 - t) * t * cx + t * t * tx;
      const py = (1 - t) * (1 - t) * fy + 2 * (1 - t) * t * cy + t * t * ty;
      this.x = px;
      this.y = py;
      await this.page.mouse.move(px, py);
      await this.draw(hold);
      await this.page.waitForTimeout(duration / steps);
    }
    if (over > 0) {
      const back = 8;
      for (let i = 1; i <= back; i++) {
        const t = ease(i / back);
        this.x = tx + (x - tx) * t;
        this.y = ty + (y - ty) * t;
        await this.page.mouse.move(this.x, this.y);
        await this.draw(hold);
        await this.page.waitForTimeout(18);
      }
    }
  }

  async center(locator) {
    const box = await locator.boundingBox();
    if (!box) throw new Error(`not visible: ${locator}`);
    return [box.x + box.width / 2, box.y + box.height / 2];
  }

  async hover(locator, opts) {
    const [x, y] = await this.center(locator);
    await this.move(x, y, opts);
  }

  async click(target, { pause = 350 } = {}) {
    if (Array.isArray(target)) await this.move(target[0], target[1]);
    else await this.hover(target);
    await this.page.waitForTimeout(pause);
    await this.draw(true);
    await this.page.mouse.down();
    await this.page.waitForTimeout(90);
    await this.page.mouse.up();
    await this.draw(false);
  }

  async type(text, delay = 70) {
    await this.page.keyboard.type(text, { delay });
  }

  async wheel(dy, times = 1, gap = 60) {
    for (let i = 0; i < times; i++) {
      await this.page.mouse.wheel(0, dy);
      await this.page.waitForTimeout(gap);
    }
  }

  async drag(x, y, opts) {
    await this.page.mouse.down();
    await this.draw(true);
    await this.move(x, y, { ...opts, hold: true });
    await this.page.mouse.up();
    await this.draw(false);
  }
}

// Pending + running jobs, from the masthead's chart.
export async function inProgress(page) {
  return page.evaluate(() => {
    let total = 0;
    for (const s of document.querySelectorAll('.job-chart.compact .job-chart-now span')) {
      const n = Number((s.textContent || '').replace(/[^0-9.]/g, ''));
      if (!Number.isNaN(n)) total += n;
    }
    return total;
  });
}

export async function waitIdle(page, timeoutMs = 900000) {
  const until = Date.now() + timeoutMs;
  let zeros = 0;
  while (Date.now() < until) {
    zeros = (await inProgress(page)) === 0 ? zeros + 1 : 0;
    if (zeros >= 10) return;
    await page.waitForTimeout(1000);
  }
  throw new Error('jobs still in progress');
}

export async function darkTheme(page) {
  const theme = await page.evaluate(() => document.documentElement.getAttribute('data-theme'));
  if (theme !== 'dark') await page.locator('button[aria-label="Light / dark theme"]').click();
}
