// demo-ansible.gif: an Ansible desired state, a new assignment stacking two
// of them on {role="frontend"} (hosts of the other engine greyed out), its
// Assess with one host's tasks live, then Apply until green.
// Usage: node demo-ansible.mjs <url> <password file> <assignment name>
// The name must be new at each take (an old one keeps its reports).
import { readFileSync } from 'node:fs';
import { open, close, darkTheme, waitIdle } from './lib.mjs';

const [
  url = 'https://10.23.6.40:8080',
  passwordFile = '../secrets/homelab-admin',
  name = `frontend-${Date.now() % 10000}`,
] = process.argv.slice(2);
const outDir = new URL('../../target/rec/ansible/', import.meta.url).pathname;
const notes = JSON.parse(readFileSync(new URL('../../target/rec/notes.json', import.meta.url), 'utf8'));

const s = await open({ url, passwordFile, outDir });
const { page, rec } = s;
const find = page.locator('input[aria-label="Find a host on the map"]');
const card = page.locator('g.group.node').filter({ has: page.locator('text.title', { hasText: name.slice(0, 20) }) }).first();
const fit = page.locator('button[title^="Zoom and pan so that everything"]');
const closePanel = page.locator('button[title="Close"]', { hasText: '×' });
const nav = (href) => page.locator(`aside a[href="${href}"]`).first();

async function pick(select, value) {
  await rec.click(select);
  await page.waitForTimeout(400);
  await select.selectOption(value);
  await page.waitForTimeout(700);
}

async function runAndWait(button, label, mark) {
  await rec.click(card.locator(`g.btn.${button}`));
  const dialog = page.locator('form.dialog');
  await dialog.waitFor();
  await page.waitForTimeout(900);
  await rec.click(dialog.getByRole('button', { name: label, exact: true }));
  rec.mark(mark);
}

try {
  await find.waitFor({ timeout: 60000 });
  await darkTheme(page);
  await waitIdle(page);
  await page.goto(`${url}/states`);
  await page.locator('td', { hasText: 'ansible-demo/webapp' }).first().waitFor({ timeout: 60000 });
  await page.waitForTimeout(1000);
  await rec.cursor();
  rec.mark('start');

  // an Ansible desired state: a role and its vars, from the Git source
  const row = page.locator('tr', { has: page.locator('td', { hasText: 'ansible-demo/webapp' }) }).first();
  await rec.hover(row.locator('td').first());
  await page.waitForTimeout(800);
  await rec.click(row.getByRole('button', { name: 'View' }));
  await page.waitForTimeout(3500);
  await rec.click(page.getByRole('button', { name: 'Close', exact: true }).first());
  await page.waitForTimeout(500);

  // a new assignment: role="frontend", stack hardening + webapp
  await rec.click(nav('/assignments'));
  const create = page.getByRole('button', { name: 'New assignment' });
  await create.waitFor();
  await page.waitForTimeout(1200);
  await rec.click(create);
  const editor = page.locator('.assignment-editor');
  await editor.waitFor();
  await rec.click(editor.getByPlaceholder('web'));
  await rec.type(name);
  await page.waitForTimeout(400);
  const pair = editor.locator('input.selector-pair');
  await rec.click(pair);
  await rec.type('role=frontend', 110);
  await page.waitForTimeout(500);
  await page.keyboard.press('Escape');
  await page.keyboard.press('Enter');
  await page.waitForTimeout(1200);
  rec.mark('stack');
  const add = editor.locator('select.chip-add');
  await pick(add, 'ansible-demo/hardening');
  await pick(add, 'ansible-demo/webapp');
  await page.waitForTimeout(1500);
  const matching = editor.getByText(/incompatible|other engine/i).first();
  if (await matching.count()) await rec.hover(matching);
  await page.waitForTimeout(3000);
  await rec.click(editor.getByRole('button', { name: 'Save', exact: true }));
  rec.mark('saved');
  await page.waitForTimeout(1500);

  // the map: its card, its hosts (never checked, "A" badges)
  await rec.click(nav('/'));
  await find.waitFor();
  await card.waitFor({ timeout: 30000 });
  await page.waitForTimeout(2500);
  await rec.click(fit);
  await page.waitForTimeout(1500);
  await rec.click(find);
  await rec.type(notes['app-']);
  await page.keyboard.press('Enter');
  await page.waitForTimeout(1500);
  await rec.click(closePanel);
  await page.waitForTimeout(500);
  // its hosts in the middle, out until its card shows too
  const view = await page.locator('.map-view').boundingBox();
  const [mx, my] = [view.x + view.width / 2, view.y + view.height / 2];
  await rec.move(mx, my);
  for (let i = 0; i < 6; i++) {
    const box = await card.boundingBox();
    const inside = box && box.x > view.x + 20 && box.y > view.y + 60
      && box.x + box.width < view.x + view.width - 20 && box.y + box.height < view.y + view.height - 20;
    if (inside) break;
    await rec.wheel(120, 1);
    await page.waitForTimeout(500);
  }
  await page.waitForTimeout(1000);
  await rec.hover(card.locator('text.title'));
  await page.waitForTimeout(2000);

  // Assess, one running host's tasks live (picked in the run panel)
  await runAndWait('assess', 'Assess', 'assess');
  const panel = page.locator('aside.map-right');
  const running = panel.locator('tr', { hasText: 'Running' }).locator('a[title="Show this host"]');
  await running.first().waitFor({ timeout: 60000 });
  await page.waitForTimeout(800);
  await rec.click(running.nth(Math.min(3, (await running.count()) - 1)));
  rec.mark('live-host');
  await page.waitForTimeout(1500);
  const live = panel.getByRole('heading', { name: 'Live' });
  if (await live.count()) await live.scrollIntoViewIfNeeded();
  await rec.hover(panel);
  await waitIdle(page);
  await page.waitForTimeout(1500);
  rec.mark('assessed');
  await rec.click(closePanel);
  await page.waitForTimeout(800);
  await rec.hover(card.locator('text.title'));
  await page.waitForTimeout(3000);

  // Apply until green, then the fixed host's tasks
  await runAndWait('apply', 'Apply', 'apply');
  await page.waitForTimeout(3000);
  await rec.move(800, 600);
  await waitIdle(page);
  await page.waitForTimeout(2500);
  rec.mark('applied');
  await rec.hover(card.locator('text.title'));
  await page.waitForTimeout(2500);
  await rec.click(find);
  await page.keyboard.press('Control+A');
  await rec.type(notes['app-']);
  await page.keyboard.press('Enter');
  rec.mark('host');
  await page.waitForTimeout(1500);
  const [hx, hy] = [view.x + view.width / 2, view.y + view.height / 2];
  await rec.move(hx - 60, hy + 40);
  await rec.move(hx, hy, { ms: 500 });
  await rec.wheel(-120, 9, 140);
  await page.waitForTimeout(2500);
  await rec.hover(panel);
  for (let i = 0; i < 6; i++) {
    await page.mouse.wheel(0, 220);
    await page.waitForTimeout(450);
  }
  await page.waitForTimeout(2500);
  rec.mark('end');
} finally {
  await close(s);
}
