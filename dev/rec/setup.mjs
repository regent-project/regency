// Before a take: host comments for the map's note badges. Not recorded.
// Usage: node setup.mjs <url> <password file>  (prints the commented hosts)
import { chromium } from 'playwright-core';
import { readFileSync, readdirSync, writeFileSync, mkdirSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

const [url = 'https://10.23.6.40:8080', passwordFile = '../secrets/homelab-admin'] = process.argv.slice(2);
const root = `${homedir()}/.cache/ms-playwright`;
const chromiumDir = readdirSync(root).filter((d) => d.startsWith('chromium-')).sort().pop();
const browser = await chromium.launch({ executablePath: join(root, chromiumDir, 'chrome-linux64', 'chrome') });
const page = await browser.newPage({ viewport: { width: 1600, height: 1000 }, colorScheme: 'dark', ignoreHTTPSErrors: true });

await page.goto(url);
await page.getByPlaceholder('Username').fill('admin');
await page.getByPlaceholder('Password').fill(readFileSync(passwordFile, 'utf8').trim());
await page.getByRole('button', { name: 'Sign in' }).click();
await page.locator('input[aria-label="Find a host on the map"]').waitFor({ timeout: 60000 });
await page.waitForTimeout(8000);

async function hostsMatching(prefix) {
  const find = page.locator('input[aria-label="Find a host on the map"]');
  await find.fill(prefix);
  await page.waitForTimeout(800);
  const ids = await page.locator('#map-find-hosts option').evaluateAll((os) => os.map((o) => o.value));
  await find.fill('');
  return ids.filter((id) => id.startsWith(prefix)).sort();
}

const notes = [
  ['app-', 'Moving to Ansible: its role stack is under review, no assignment yet.'],
  ['web-', 'Behind the new load balancer since Monday: report anything odd.'],
  ['db-', 'Disk replaced on Tuesday, watch the I/O graphs this week.'],
];
const commented = {};
for (const [prefix, text] of notes) {
  const ids = await hostsMatching(prefix);
  if (ids.length === 0) {
    console.log(`no host ${prefix}*`);
    continue;
  }
  const id = ids[Math.min(3, ids.length - 1)];
  await page.goto(`${url}/hosts/${encodeURIComponent(id)}`);
  const box = page.getByPlaceholder('Add a comment for the team…');
  await box.waitFor({ timeout: 30000 });
  if ((await page.getByText(text).count()) === 0) {
    await box.fill(text);
    await page.getByRole('button', { name: 'Comment', exact: true }).click();
    await page.getByText(text).first().waitFor({ timeout: 15000 });
  }
  commented[prefix] = id;
  console.log(`${id}: ${text}`);
  await page.goto(url);
  await page.locator('input[aria-label="Find a host on the map"]').waitFor({ timeout: 60000 });
  await page.waitForTimeout(5000);
}
await browser.close();
const out = new URL('../../target/rec/', import.meta.url).pathname;
mkdirSync(out, { recursive: true });
writeFileSync(`${out}notes.json`, JSON.stringify(commented));
