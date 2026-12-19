// Off camera: pause the lab's schedules during takes, then resume them.
// Usage: node schedules.mjs disable|enable [url] [password file]
import { readFileSync, writeFileSync, existsSync } from 'node:fs';
import { open, close } from './lib.mjs';

const [action = 'disable', url = 'https://10.23.6.40:8080', passwordFile = '../secrets/homelab-admin'] = process.argv.slice(2);
const label = action === 'enable' ? 'Enable' : 'Disable';
const s = await open({ url, passwordFile, outDir: new URL('../../target/rec/schedules/', import.meta.url).pathname });
const { page } = s;
try {
  await page.locator('input[aria-label="Find a host on the map"]').waitFor({ timeout: 60000 });
  await page.goto(`${url}/schedules`);
  await page.getByRole('button', { name: 'Refresh list' }).waitFor();
  await page.waitForTimeout(3000);
  // the ones paused here, so that resuming leaves the others as they were
  const kept = new URL('../../target/rec/paused-schedules.json', import.meta.url);
  const paused = action === 'enable' && existsSync(kept) ? JSON.parse(readFileSync(kept, 'utf8')) : [];
  const done = [];
  for (;;) {
    const rows = page.locator('tr', { has: page.getByRole('button', { name: label, exact: true }) });
    let row = null;
    for (let i = 0; i < (await rows.count()); i++) {
      const name = (await rows.nth(i).locator('td').first().innerText()).replace(/\s+/g, '');
      if (!done.includes(name) && (action !== 'enable' || paused.includes(name))) {
        row = [rows.nth(i), name];
        break;
      }
    }
    if (!row) break;
    await row[0].getByRole('button', { name: label, exact: true }).click();
    done.push(row[1]);
    await page.waitForTimeout(2000);
  }
  if (action !== 'enable') writeFileSync(kept, JSON.stringify(done));
  console.log(`schedules ${label.toLowerCase()}d: ${done.join(', ') || 'none'}`);
} finally {
  await close(s);
}
