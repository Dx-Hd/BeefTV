import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { existsSync } from 'node:fs';
import { chromium } from 'playwright';

let script = '';
for await (const chunk of process.stdin) script += chunk;
const paths = [];
const sessionId = 'durable:11111111-2222-3333-4444-555555555555';
let active = null, stream = null, turns = [], turnNumber = 0, chats = 0, charges = 0, dropNext = false;
const server = createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  if (url.pathname === '/harness.js') {
    res.writeHead(200, { 'Content-Type': 'text/javascript' });
    res.end(script);
    return;
  }
  if (!url.pathname.startsWith('/api/')) {
    res.writeHead(200, { 'Content-Type': 'text/html' });
    res.end('<html><div id="root"></div><script type="module" src="/harness.js"></script></html>');
    return;
  }
  paths.push(url.pathname);
  const reply = data => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ code: 0, data }));
  };
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  const body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString()) : {};
  if (url.pathname === '/api/team/text-models') return reply({ models: [{ modelKey: 'fixture::model', displayName: '测试模型', capability: 'text', protocol: 'chat-completion', pointsPerCall: 7, maxOutputTokens: 80, configRevision: 2, rateRevision: 3 }] });
  if (url.pathname.endsWith('/assistant/status')) return reply({ available: true });
  if (url.pathname.endsWith('/assistant/sessions')) return reply({ currentSessionId: sessionId, sessions: [] });
  if (url.pathname.endsWith('/assistant/history')) return reply({ sessionId, turns, active });
  if (url.pathname.endsWith('/assistant/ui-session')) return reply({ token: 'synthetic-only', expiresAt: new Date(Date.now() + 1800000).toISOString() });
  if (url.pathname === '/api/team/assistant/turns') return reply({ turnId: (++turnNumber).toString(16).padStart(48, '0') });
  if (url.pathname === '/api/team/assistant/chat') {
    chats++;
    const quote = { turnId: body.turnId, sessionId, callId: `durable:${String(chats).padStart(64, '0')}`, modelKey: body.modelKey,
      points: 7, canvasRevision: 1, maxOutputTokens: 80, configRevision: 2, rateRevision: 3 };
    active = { turnId: body.turnId, requestId: body.requestId, userText: body.message, selectedNodeIds: body.selectedNodeIds,
      permissionMode: body.permissionMode, status: 'running', createdAt: '2026-01-01', teamModelQuote: quote };
    res.writeHead(200, { 'Content-Type': 'application/x-ndjson' });
    res.write(JSON.stringify({ type: 'session', sessionId }) + '\n' + JSON.stringify({ type: 'team_model_quote', quote }) + '\n');
    if (dropNext) { dropNext = false; res.end(); } else stream = res;
    return;
  }
  if (url.pathname === '/api/team/assistant/chat/confirm') {
    assert.ok(active);
    assert.equal(body.turnId, active.turnId);
    assert.equal(body.sessionId, sessionId);
    assert.equal(body.callId, active.teamModelQuote.callId);
    const accepted = body.accepted === true;
    if (accepted) charges++;
    const turn = { turnId: active.turnId, sessionId, userText: active.userText, selectedNodeIds: active.selectedNodeIds,
      reply: accepted ? '已读取画布' : '', toolCalls: accepted ? [{ tool: 'canvas.get' }] : [], change: null,
      proposals: [], error: null, cancelled: !accepted, createdAt: '2026-01-01' };
    turns.push(turn);
    active = null;
    if (stream) { stream.end(JSON.stringify({ ...turn, type: 'turn_end' }) + '\n'); stream = null; }
    return reply({ accepted });
  }
  return reply({});
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const origin = `http://127.0.0.1:${server.address().port}`;
const chrome = 'C:/Program Files/Google/Chrome/Application/chrome.exe';
const executablePath = process.env.CHROME_PATH || (process.platform === 'win32' && existsSync(chrome) ? chrome : undefined);
const browser = await chromium.launch({ headless: true, executablePath, timeout: 15000 });
try {
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/*', route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
  await page.goto(`${origin}/?team-gate`);
  await page.getByRole('button', { name: '启用团队助手' }).waitFor();
  assert.equal(await page.getByTestId('assistant-open').innerText(), 'false');
  await page.getByRole('button', { name: '重新读取', exact: true }).click();
  await page.getByRole('button', { name: '开始', exact: true }).click();
  await page.getByRole('button', { name: '新建对话', exact: true }).click();
  await page.getByRole('button', { name: '切换对话', exact: true }).click();
  await page.getByRole('button', { name: '刷新状态', exact: true }).click();
  await page.waitForTimeout(400);
  assert.deepEqual(paths, []);
  const history = page.waitForResponse(response => new URL(response.url()).pathname === '/api/team/assistant/history');
  await page.getByRole('button', { name: '启用团队助手' }).click();
  await history;
  assert.ok(paths.includes('/api/team/assistant/status'));
  assert.ok(paths.includes('/api/team/assistant/sessions'));
  assert.ok(paths.every(path => path.startsWith('/api/team/assistant/')));

  await page.getByRole('button', { name: '开始', exact: true }).click();
  assert.equal(await page.getByTestId('team-quote').innerText(), '7');
  await page.getByRole('button', { name: '拒绝积分' }).click();
  await page.waitForFunction(() => document.querySelector('[data-testid="streaming"]')?.textContent === 'false');
  assert.equal(charges, 0);
  await page.getByRole('button', { name: '开始', exact: true }).click();
  await page.getByTestId('team-quote').waitFor();
  await page.getByRole('button', { name: '确认积分' }).click();
  await page.getByTestId('history').filter({ hasText: '已读取画布' }).waitFor();
  assert.equal(charges, 1);
  await page.waitForFunction(() => document.querySelector('[data-testid="streaming"]')?.textContent === 'false');
  dropNext = true;
  await page.getByRole('button', { name: '开始', exact: true }).click();
  await page.getByTestId('team-quote').waitFor();
  await page.getByRole('button', { name: '确认积分' }).click();
  await page.waitForFunction(() => (document.querySelector('[data-testid="history"]')?.textContent?.match(/已读取画布/g) || []).length === 2, { timeout: 10000 });
  assert.equal(charges, 2);
  assert.equal(chats, 3);
  assert.ok(paths.every(path => path.startsWith('/api/team/')));
  assert.deepEqual(errors, []);
  await context.close();

  const viewer = await browser.newContext();
  const viewerPage = await viewer.newPage();
  await viewerPage.route('**/*', route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
  await viewerPage.goto(`${origin}/?team-gate&viewer`);
  const viewerHistory = viewerPage.waitForResponse(response => new URL(response.url()).pathname === '/api/team/assistant/history');
  await viewerPage.getByRole('button', { name: '启用团队助手' }).click();
  await viewerHistory;
  const beforeViewer = chats;
  await viewerPage.getByRole('button', { name: '开始', exact: true }).click();
  await viewerPage.getByTestId('error').filter({ hasText: '当前团队对话不能执行此请求' }).waitFor();
  assert.equal(chats, beforeViewer);
  assert.equal(charges, 2);
  await viewer.close();

  paths.length = 0;
  const personal = await browser.newContext();
  const personalPage = await personal.newPage();
  await personalPage.route('**/*', route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
  const personalHistory = personalPage.waitForResponse(response => new URL(response.url()).pathname === '/api/assistant/history');
  await personalPage.goto(`${origin}/?personal-gate`);
  await personalHistory;
  assert.ok(paths.includes('/api/assistant/status'));
  assert.ok(paths.includes('/api/assistant/sessions'));
  assert.ok(paths.every(path => !path.startsWith('/api/team/')));
  await personal.close();
  console.log('助手启用门禁验证通过');
} finally {
  await browser.close();
  await new Promise(resolve => server.close(resolve));
}
