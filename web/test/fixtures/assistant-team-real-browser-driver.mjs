import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { chromium } from 'playwright';

let raw = '';
for await (const chunk of process.stdin) raw += chunk;
const { origin } = JSON.parse(raw);
const chrome = 'C:/Program Files/Google/Chrome/Application/chrome.exe';
const executablePath = process.env.CHROME_PATH || (process.platform === 'win32' && existsSync(chrome) ? chrome : undefined);
const browser = await chromium.launch({ headless: true, executablePath, timeout: 15000 });
try {
  const context = await browser.newContext({ viewport: { width: 1100, height: 900 } });
  const page = await context.newPage();
  const unexpected = [], errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/*', route => {
    const url = new URL(route.request().url());
    if (url.origin !== origin) { unexpected.push(url.origin); return route.abort(); }
    if (url.pathname.startsWith('/api/') && !url.pathname.startsWith('/api/team/')) unexpected.push(url.pathname);
    return route.continue();
  });
  await page.goto(`${origin}/fixture/team-assistant`);
  const input = page.getByRole('textbox', { name: '给助手的消息' });
  await input.waitFor({ timeout: 10000 }).catch(async error => { throw new Error(`${error.message}\nerrors=${JSON.stringify(errors)}\npage=${(await page.locator('body').innerText()).slice(0, 1200)}`); });
  await page.getByRole('button', { name: '发送', exact: true }).waitFor();
  await input.fill('先读取画布');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  let quote = page.getByRole('group', { name: '确认助手模型积分' });
  await quote.waitFor();
  assert.match(await quote.innerText(), /7 积分/);
  await quote.getByRole('button', { name: /拒\s*绝/ }).click();
  await quote.waitFor({ state: 'hidden' });
  await page.getByRole('button', { name: '发送', exact: true }).waitFor({ state: 'visible' });
  await input.fill('请读取画布');
  await page.getByRole('button', { name: '发送', exact: true }).click();
  quote = page.getByRole('group', { name: '确认助手模型积分' });
  await quote.waitFor();
  const firstCall = await page.getByTestId('active-call').innerText();
  await page.reload();
  await quote.waitFor();
  assert.equal(await page.getByTestId('active-call').innerText(), firstCall);
  await quote.getByRole('button', { name: /确\s*认\s*调\s*用/ }).click();
  await page.waitForFunction(first => {
    const current = document.querySelector('[data-testid="active-call"]')?.textContent;
    return Boolean(current && current !== first);
  }, firstCall, { timeout: 15000 });
  const secondCall = await page.getByTestId('active-call').innerText();
  await page.reload();
  await quote.waitFor();
  assert.equal(await page.getByTestId('active-call').innerText(), secondCall);
  await quote.getByRole('button', { name: /确\s*认\s*调\s*用/ }).click();
  await page.getByText('synthetic answer', { exact: false }).first().waitFor({ timeout: 15000 });
  await page.waitForFunction(() => Number(document.querySelector('[data-testid="canvas-refreshes"]')?.textContent) > 0, null, { timeout: 15000 });
  assert.deepEqual(unexpected, []);
  assert.deepEqual(errors, []);
  await context.close();

  const viewer = await browser.newContext({ viewport: { width: 1100, height: 900 } });
  const viewerPage = await viewer.newPage();
  await viewerPage.route('**/*', route => {
    const url = new URL(route.request().url());
    if (url.origin !== origin) { unexpected.push(url.origin); return route.abort(); }
    if (url.pathname.startsWith('/api/') && !url.pathname.startsWith('/api/team/')) unexpected.push(url.pathname);
    return route.continue();
  });
  await viewerPage.goto(`${origin}/fixture/team-assistant?viewer=1`);
  const viewerInput = viewerPage.getByRole('textbox', { name: '给助手的消息' });
  await viewerInput.waitFor({ state: 'attached' });
  assert.equal(await viewerInput.getAttribute('aria-disabled'), 'true');
  assert.equal(await viewerPage.getByRole('button', { name: '发送', exact: true }).isDisabled(), true);
  assert.deepEqual(unexpected, []);
  await viewer.close();
  console.log('团队助手真实侧栏验证通过');
} finally { await browser.close(); }
