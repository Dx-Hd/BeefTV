import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { chromium } from 'playwright';

let raw = '';
for await (const chunk of process.stdin) raw += chunk;
const input = JSON.parse(raw);
const target = new URL(input.origin);
assert.equal(target.protocol, 'http:');
assert.equal(target.hostname, '127.0.0.1');
const chrome = 'C:/Program Files/Google/Chrome/Application/chrome.exe';
const executablePath = process.platform === 'win32' && existsSync(chrome) ? chrome : undefined;
const browser = await chromium.launch({ headless: true, executablePath, args: ['--disable-background-networking', '--disable-component-update', '--no-first-run'] });
const blocked = [], errors = [], requests = [], failures = [];
const contexts = [];
const fixtureHeaders = { 'X-Assistant-Fixture': input.fixtureKey };

async function open(role) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
  contexts.push(context);
  const page = await context.newPage();
  page.setDefaultTimeout(20000);
  page.on('pageerror', error => errors.push(error.message));
  page.on('response', response => {
    const url = new URL(response.url());
    if (url.origin === input.origin && url.pathname.startsWith('/api/') && response.status() >= 400) {
      const failure = { path: url.pathname, status: response.status() };
      failures.push(failure);
      void response.json().then(body => { failure.reason = body?.reason || ''; }).catch(() => {});
    }
  });
  page.on('request', request => {
    const url = new URL(request.url());
    if (url.origin === input.origin && url.pathname.startsWith('/api/')) requests.push(`${request.method()} ${url.pathname}`);
  });
  await context.route('**/*', route => {
    const url = new URL(route.request().url());
    if (url.origin !== input.origin) { blocked.push(url.origin); return route.abort(); }
    return route.continue();
  });
  await page.goto(`${input.origin}/team.html`, { waitUntil: 'domcontentloaded', timeout: 60000 });
  await page.getByRole('button', { name: '按团队编号登录', exact: true }).click();
  await page.getByLabel('团队编号').fill(input.teamId);
  await page.getByLabel('成员账号').fill(`assistant-${role}`);
  await page.getByLabel('密码').fill('fixture-password');
  await page.getByRole('button', { name: /^登\s*录$/ }).click();
  await page.getByRole('listitem').filter({ hasText: '助手团队画布' }).getByRole('button', { name: '打开', exact: true }).click();
  const frame = page.frameLocator('iframe[title="团队画布"]');
  await frame.locator('[data-canvas-editor]').waitFor({ timeout: 60000 });
  const toggle = frame.getByRole('button', { name: 'Agent', exact: true }).first();
  await toggle.waitFor();
  if (await toggle.getAttribute('aria-pressed') !== 'true') await toggle.click();
  return { context, page, frame };
}

async function snapshot(page) {
  const response = await page.request.get(`${input.origin}/__fixture__/snapshot`, { headers: fixtureHeaders });
  assert.equal(response.status(), 200);
  return response.json();
}
async function stop(page, expected) {
  const response = await page.request.post(`${input.origin}/__fixture__/stop`, { headers: fixtureHeaders });
  assert.equal(response.status(), expected);
  if (expected === 409) assert.equal((await response.json()).reason, 'host_busy');
}
async function send(frame, text) {
  const inputBox = frame.getByRole('textbox', { name: '给助手的消息' });
  await inputBox.waitFor();
  await inputBox.fill(text);
  await frame.getByRole('button', { name: '发送', exact: true }).click();
  const quote = frame.getByRole('group', { name: '确认助手模型积分' });
  await quote.waitFor();
  assert.match(await quote.innerText(), /7 积分/);
  return quote;
}
async function reloadFrame(page) {
  const handle = await page.locator('iframe[title="团队画布"]').elementHandle();
  const frame = await handle.contentFrame();
  await Promise.all([frame.waitForNavigation({ waitUntil: 'domcontentloaded' }), frame.evaluate(() => window.location.reload())]);
  const current = page.frameLocator('iframe[title="团队画布"]');
  await current.locator('[data-canvas-editor]').waitFor({ timeout: 60000 });
  return current;
}
async function waitForCalls(page, expected) {
  const until = Date.now() + 20000;
  while (Date.now() < until) {
    const value = await snapshot(page);
    if (value.calls === expected) return value;
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error(`synthetic model did not reach call ${expected}`);
}

try {
  const editor = await open('editor');
  let frame = editor.frame;
  let quote = await send(frame, '先拒绝这次调用');
  await stop(editor.page, 409);
  await quote.getByRole('button', { name: /拒\s*绝/ }).click();
  await quote.waitFor({ state: 'hidden' });
  assert.deepEqual(await snapshot(editor.page), { calls: 0, charges: 0, balance: 200 });

  quote = await send(frame, '请创建一个测试节点');
  frame = await reloadFrame(editor.page);
  quote = frame.getByRole('group', { name: '确认助手模型积分' });
  await quote.waitFor({ timeout: 20000 });
  await stop(editor.page, 409);
  await quote.getByRole('button', { name: /确\s*认\s*调\s*用/ }).click();
  await waitForCalls(editor.page, 1);
  await stop(editor.page, 409);
  assert.equal((await editor.page.request.post(`${input.origin}/__fixture__/release-model`, { headers: fixtureHeaders })).status(), 204);
  await quote.waitFor({ state: 'hidden' });
  await quote.waitFor({ timeout: 30000 });
  frame = await reloadFrame(editor.page);
  quote = frame.getByRole('group', { name: '确认助手模型积分' });
  await quote.waitFor({ timeout: 20000 });
  await quote.getByRole('button', { name: /确\s*认\s*调\s*用/ }).click();
  await frame.getByText('编辑助手完成', { exact: false }).first().waitFor({ timeout: 30000 });
  await frame.getByText('助手测试节点', { exact: true }).first().waitFor({ timeout: 20000 });
  assert.deepEqual(await snapshot(editor.page), { calls: 2, charges: 2, balance: 186 });

  await frame.getByLabel('添加参考素材文件').setInputFiles({ name: '合成图片.png', mimeType: 'image/png', buffer: Buffer.from(input.png, 'base64') });
  await frame.getByRole('button', { name: '移除 合成图片.png' }).waitFor({ timeout: 30000 });
  await frame.getByRole('img', { name: '合成图片.png' }).waitFor({ timeout: 20000 });
  assert.ok(await frame.getByRole('img', { name: '合成图片.png' }).evaluate(async image => { await image.decode(); return image.naturalWidth > 0; }));
  frame = await reloadFrame(editor.page);
  await frame.getByRole('button', { name: '移除 合成图片.png' }).waitFor({ timeout: 20000 });
  quote = await send(frame, '先拒绝这张合成图片');
  await quote.getByRole('button', { name: /拒\s*绝/ }).click();
  await quote.waitFor({ state: 'hidden' });
  assert.deepEqual(await snapshot(editor.page), { calls: 2, charges: 2, balance: 186 });
  await frame.getByLabel('添加参考素材文件').setInputFiles({ name: '合成图片.png', mimeType: 'image/png', buffer: Buffer.from(input.png, 'base64') });
  await frame.getByRole('button', { name: '移除 合成图片.png' }).waitFor({ timeout: 30000 });
  quote = await send(frame, '请检查这张合成图片');
  assert.deepEqual(await snapshot(editor.page), { calls: 2, charges: 2, balance: 186 });
  frame = await reloadFrame(editor.page);
  quote = frame.getByRole('group', { name: '确认助手模型积分' });
  await quote.waitFor({ timeout: 20000 });
  await quote.getByRole('button', { name: /确\s*认\s*调\s*用/ }).click();
  await frame.getByText('图片助手完成', { exact: false }).first().waitFor({ timeout: 30000 });
  assert.deepEqual(await snapshot(editor.page), { calls: 3, charges: 3, balance: 179 });
  await frame.getByRole('button', { name: '画布素材', exact: true }).click();
  await frame.getByLabel('画布参考素材').getByRole('button', { name: '合成画布图片' }).click();
  await frame.getByRole('button', { name: '移除 合成画布图片' }).waitFor();
  quote = await send(frame, '请检查画布参考图片');
  await quote.getByRole('button', { name: /确\s*认\s*调\s*用/ }).click();
  await frame.getByText('画布图片助手完成', { exact: false }).first().waitFor({ timeout: 30000 });
  assert.deepEqual(await snapshot(editor.page), { calls: 4, charges: 4, balance: 172 });
  await frame.getByLabel('助手模型').click();
  await frame.getByRole('option', { name: /gemini-fixture/i }).click();
  await frame.getByLabel('添加参考素材文件').setInputFiles({ name: '合成音频.wav', mimeType: 'audio/wav', buffer: Buffer.from(input.wav, 'base64') });
  await frame.getByRole('button', { name: '移除 合成音频.wav' }).waitFor({ timeout: 30000 });
  await frame.getByLabel('合成音频.wav 起始秒').fill('0.2');
  await frame.getByLabel('合成音频.wav 结束秒').fill('0.8');
  quote = await send(frame, '请听这段合成音频');
  assert.deepEqual(await snapshot(editor.page), { calls: 4, charges: 4, balance: 172 });
  frame = await reloadFrame(editor.page);
  quote = frame.getByRole('group', { name: '确认助手模型积分' });
  await quote.waitFor({ timeout: 20000 });
  await quote.getByRole('button', { name: /确\s*认\s*调\s*用/ }).click();
  await frame.getByText('音频助手完成', { exact: false }).first().waitFor({ timeout: 30000 });
  assert.deepEqual(await snapshot(editor.page), { calls: 5, charges: 5, balance: 165 });
  await editor.context.close();

  const admin = await open('admin');
  frame = admin.frame;
  quote = await send(frame, '管理员拒绝这次调用');
  await quote.getByRole('button', { name: /拒\s*绝/ }).click();
  await quote.waitFor({ state: 'hidden' });
  assert.deepEqual(await snapshot(admin.page), { calls: 5, charges: 5, balance: 165 });
  quote = await send(frame, '管理员确认一次调用');
  await quote.getByRole('button', { name: /确\s*认\s*调\s*用/ }).click();
  await frame.getByText('管理员助手完成', { exact: false }).first().waitFor({ timeout: 30000 });
  assert.deepEqual(await snapshot(admin.page), { calls: 6, charges: 6, balance: 158 });

  async function sessions(token) {
    const response = await admin.page.request.get(`${input.origin}/api/team/assistant/sessions?canvasId=assistant-browser-canvas`, { headers: { Authorization: `Bearer ${token}` } });
    assert.equal(response.status(), 200);
    return (await response.json()).data.sessions.map(session => session.sessionId);
  }
  const editorSessions = await sessions(input.editorToken);
  const adminSessions = await sessions(input.adminToken);
  assert.ok(editorSessions.length && adminSessions.length);
  assert.ok(!editorSessions.includes(input.personalSession) && !adminSessions.includes(input.personalSession));
  assert.ok(editorSessions.every(id => !adminSessions.includes(id)));
  await admin.context.close();

  const switched = await open('editor');
  async function assetCount() {
    const response = await switched.page.request.get(`${input.origin}/api/team/assets`, { headers: { Authorization: `Bearer ${input.editorToken}` } });
    assert.equal(response.status(), 200);
    return (await response.json()).data.length;
  }
  const assetsBeforeSwitch = await assetCount();
  let uploaded, releaseUpload, uploadFinished;
  const uploadReached = new Promise(resolve => { uploaded = resolve; });
  const uploadRelease = new Promise(resolve => { releaseUpload = resolve; });
  const uploadHandled = new Promise(resolve => { uploadFinished = resolve; });
  await switched.page.route('**/api/team/resources', async route => {
    if (route.request().method() !== 'POST') return route.continue();
    const response = await route.fetch();
    uploaded();
    await uploadRelease;
    await route.fulfill({ response });
    uploadFinished();
  });
  await switched.frame.getByLabel('添加参考素材文件').setInputFiles({ name: '切换账号.png', mimeType: 'image/png', buffer: Buffer.from(input.png, 'base64') });
  await uploadReached;
  const switchedHandle = await switched.page.locator('iframe[title="团队画布"]').elementHandle();
  const switchedFrame = await switchedHandle.contentFrame();
  await switchedFrame.evaluate(async () => {
    const sessions = await import('/src/services/team-canvas-session.ts');
    sessions.endTeamCanvasSession(sessions.getTeamCanvasSession());
  });
  releaseUpload();
  await uploadHandled;
  await switched.frame.getByText('切换账号.png', { exact: false }).waitFor({ state: 'hidden', timeout: 20000 });
  assert.equal(await assetCount(), assetsBeforeSwitch);
  await switched.context.close();

  const viewer = await open('viewer');
  const viewerInput = viewer.frame.getByRole('textbox', { name: '给助手的消息' });
  await viewerInput.waitFor({ state: 'attached' });
  assert.equal(await viewerInput.getAttribute('aria-disabled'), 'true');
  assert.equal(await viewer.frame.getByRole('button', { name: '发送', exact: true }).isDisabled(), true);
  assert.equal(await viewer.frame.getByRole('button', { name: '添加参考素材', exact: true }).isDisabled(), true);
  const denied = await viewer.page.request.post(`${input.origin}/api/team/assistant/turns`, {
    headers: { Authorization: `Bearer ${input.viewerToken}` }, data: { canvasId: 'assistant-browser-canvas', permission: 'edit' },
  });
  assert.equal(denied.status(), 403);
  assert.deepEqual(await snapshot(viewer.page), { calls: 6, charges: 6, balance: 158 });
  assert.ok(requests.every(item => item.includes(' /api/team/')));
  assert.deepEqual(blocked, []);
  assert.deepEqual(errors, []);
  console.log('real team CanvasPage and assistant lifecycle passed');
} catch (error) {
  const context = contexts.at(-1);
  const page = context?.pages()[0];
  let body = '', frameText = '';
  if (page && !page.isClosed()) {
    body = (await page.locator('body').innerText().catch(() => '')).slice(0, 2000);
    if (await page.locator('iframe[title="团队画布"]').count()) frameText = (await page.frameLocator('iframe[title="团队画布"]').locator('body').innerText().catch(() => '')).slice(0, 3000);
  }
  console.error({ requests, failures, blocked, errors, body, frame: frameText });
  throw error;
} finally {
  for (const context of contexts) await context.close().catch(() => {});
  await browser.close();
}
