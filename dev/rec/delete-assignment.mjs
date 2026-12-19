// Off camera: delete an assignment of an API source (a failed take's).
// Usage: node delete-assignment.mjs <source/name> [url] [password file]
import { open, close } from './lib.mjs';

const [reference, url = 'https://10.23.6.40:8080', passwordFile = '../secrets/homelab-admin'] = process.argv.slice(2);
const s = await open({ url, passwordFile, outDir: new URL('../../target/rec/delete/', import.meta.url).pathname });
const { page } = s;
try {
  await page.locator('input[aria-label="Find a host on the map"]').waitFor({ timeout: 60000 });
  await page.goto(`${url}/assignments`);
  const row = page.locator('tr', { has: page.locator('td a', { hasText: reference }) }).first();
  await row.waitFor({ timeout: 60000 });
  await row.getByRole('button', { name: 'Delete', exact: true }).click();
  await page.locator('.dialog').getByRole('button', { name: 'Delete', exact: true }).click();
  await row.waitFor({ state: 'detached', timeout: 30000 });
  console.log(`deleted ${reference}`);
} finally {
  await close(s);
}
