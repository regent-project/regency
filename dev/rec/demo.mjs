// demo.gif: the fleet map, a host's notes and engine badge, Apply of an
// assignment with a few red hosts until it is green, then a fixed host's log.
// Usage: node demo.mjs <url> <password file> [assignment]
import { readFileSync } from 'node:fs';
import { open, close, darkTheme, waitIdle } from './lib.mjs';

const [
  url = 'https://10.23.6.40:8080',
  passwordFile = '../secrets/homelab-admin',
  assignment = 'baseline',
] = process.argv.slice(2);
const outDir = new URL('../../target/rec/demo/', import.meta.url).pathname;
const notes = JSON.parse(readFileSync(new URL('../../target/rec/notes.json', import.meta.url), 'utf8'));

const s = await open({ url, passwordFile, outDir });
const { page, rec } = s;
const find = page.locator('input[aria-label="Find a host on the map"]');
const card = (name) => page.locator('g.group.node').filter({ has: page.locator('text.title', { hasText: name }) }).first();
const fit = page.locator('button[title^="Zoom and pan so that everything"]');
const closePanel = page.locator('button[title="Close"]', { hasText: '×' });

async function mapCenter() {
  const box = await page.locator('.map-view').boundingBox();
  return [box.x + box.width / 2, box.y + box.height / 2];
}

// a host the Apply fixed (remediated), not selected by `web` (some of those
// stay red there: locked nginx); looked up in a second page, which has its
// own video
async function pickFixed() {
  const other = await s.context.newPage();
  try {
    await other.goto(`${url}/hosts`);
    const selects = other.locator('label.filter select');
    await other.locator('td a[href^="/hosts/"]').first().waitFor({ timeout: 60000 });
    await selects.nth(1).locator(`option[value$="/${assignment}"]`).waitFor({ state: 'attached', timeout: 60000 });
    const values = await selects.nth(1).locator('option').evaluateAll((os) => os.map((o) => o.value));
    await selects.nth(1).selectOption(values.find((v) => v.endsWith(`/${assignment}`)));
    await selects.nth(0).locator('option[value="remediated"]').waitFor({ state: 'attached', timeout: 60000 });
    await selects.nth(0).selectOption('remediated');
    await other.waitForTimeout(2000);
    const ids = await other.locator('td a[href^="/hosts/"]').evaluateAll((as) => as.map((a) => a.textContent));
    const id = ids.find((i) => /^(db|cache)-/.test(i)) ?? ids.find((i) => !/^(web|api|regops)-/.test(i)) ?? ids[0];
    if (!id) throw new Error(`no remediated host on ${assignment}`);
    console.log(`fixed host to show: ${id}`);
    return id;
  } finally {
    await other.close();
  }
}

try {
  await find.waitFor({ timeout: 60000 });
  await darkTheme(page);
  await waitIdle(page);
  await page.waitForTimeout(8000);
  await fit.click();
  await page.waitForTimeout(1500);
  await rec.cursor();
  rec.mark('start');

  // the fleet, then an assignment's ribbons
  await rec.move(800, 520);
  await page.waitForTimeout(1200);
  await rec.hover(card(assignment).locator('text.title'));
  await page.waitForTimeout(2600);

  rec.mark('find');
  // a commented host: its notes, then zoomed in: names, engine and note badges
  await rec.click(find);
  await rec.type(notes['db-']);
  await page.keyboard.press('Enter');
  await page.waitForTimeout(1800);
  await page.waitForTimeout(2600);
  await rec.click(closePanel);
  await page.waitForTimeout(500);
  const [hx, hy] = await mapCenter();
  await rec.move(hx, hy);
  await rec.wheel(-120, 10, 140);
  rec.mark('zoomed');
  await page.waitForTimeout(900);
  await rec.move(hx + 1, hy + 1, { ms: 200 });
  await page.waitForTimeout(3500);
  await rec.move(hx + 160, hy + 90);
  await page.waitForTimeout(1500);

  // back to the whole fleet, Apply
  await rec.click(fit);
  await page.waitForTimeout(1500);
  await rec.hover(card(assignment).locator('text.title'));
  await page.waitForTimeout(1200);
  if (process.env.DRY) throw new Error('dry run: stopped before Apply');
  await rec.click(card(assignment).locator('g.btn.apply'));
  const dialog = page.locator('form.dialog');
  await dialog.waitFor();
  await page.waitForTimeout(900);
  await rec.click(dialog.getByRole('button', { name: 'Apply', exact: true }));
  rec.mark('apply');
  await page.waitForTimeout(2500);
  const presence = page.locator('a.presence.running');
  if (await presence.count()) {
    await rec.hover(presence);
    await page.waitForTimeout(2200);
  }
  await rec.move(820, 560);
  await page.waitForTimeout(3000);
  await waitIdle(page);
  await page.waitForTimeout(2500);
  rec.mark('done');
  const fixed = await pickFixed();
  await rec.hover(card(assignment).locator('text.title'));
  await page.waitForTimeout(2500);

  // a host it fixed: its last known state and log
  await rec.click(find);
  await page.keyboard.press('Control+A');
  await rec.type(fixed);
  await page.keyboard.press('Enter');
  rec.mark('host');
  await page.waitForTimeout(2500);
  const panel = page.locator('aside.map-right');
  const [px, py] = await rec.center(panel);
  await rec.move(px, py);
  for (let i = 0; i < 6; i++) {
    await page.mouse.wheel(0, 220);
    await page.waitForTimeout(450);
  }
  await page.waitForTimeout(2500);
  rec.mark('end');
} finally {
  await close(s);
}
