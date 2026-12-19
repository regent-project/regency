// Off camera: Apply assignments from the map and wait for their jobs, so
// that a take starts with only the assignment it shows in red.
// Usage: node apply.mjs <url> <password file> <assignment>...
import { open, close, waitIdle } from './lib.mjs';

const [url = 'https://10.23.6.40:8080', passwordFile = '../secrets/homelab-admin', ...names] = process.argv.slice(2);
const s = await open({ url, passwordFile, outDir: new URL('../../target/rec/apply/', import.meta.url).pathname });
const { page } = s;
try {
  await page.locator('input[aria-label="Find a host on the map"]').waitFor({ timeout: 60000 });
  await page.waitForTimeout(8000);
  for (const name of names) {
    const card = page.locator('g.group.node').filter({ has: page.locator('text.title', { hasText: name }) }).first();
    await card.locator('g.btn.apply').click();
    const dialog = page.locator('form.dialog');
    await dialog.getByRole('button', { name: 'Apply', exact: true }).click();
    console.log(`applying ${name}`);
    await page.waitForTimeout(5000);
    const close = page.locator('aside.map-right button[title="Close"]').first();
    if (await close.count()) await close.click();
    await page.waitForTimeout(1000);
  }
  await page.waitForTimeout(10000);
  await waitIdle(page, 1800000);
  console.log('no job in progress');
} finally {
  await close(s);
}
