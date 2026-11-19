import assert from "node:assert/strict";
import { before, after, beforeEach, test } from "node:test";
import { execFile } from "node:child_process";
import { once } from "node:events";
import { existsSync, readFileSync } from "node:fs";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { text } from "node:stream/consumers";
import { promisify } from "node:util";
import { chromium } from "playwright";

const run = promisify(execFile);
let browser;
let server;
let origin;

async function openPage() {
    const page = await browser.newPage({ viewport: { width: 960, height: 760 } });
    await page.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
    return page;
}

async function openBeefTVAccount(page) {
    await page.getByRole("button", { name: "账号：测试团队账号", exact: true }).click();
    await page.getByRole("menuitem", { name: "BeefTV 账户", exact: true }).click();
}
const version = readFileSync(new URL("../../VERSION", import.meta.url), "utf8").trim();

function createGate() {
    let enteredResolve;
    let releaseResolve;
    const entered = new Promise((resolve) => { enteredResolve = resolve; });
    const released = new Promise((resolve) => { releaseResolve = resolve; });
    return {
        enter: () => {
            enteredResolve();
            return released;
        },
        entered,
        release: () => releaseResolve(),
    };
}

let connectionState = "disconnected";
let startCalls = 0;
let connectionReads = 0;
let catalogReads = 0;
let failCatalogReads = 0;
let blockNextConnectionPoll = false;
let connectionPollGate = createGate();
let blockCuratedRemote = false;
let curatedGate = createGate();
let failCuratedRemote = false;
let failNpmSearch = false;
let balanceCny = "28.50";
let checkoutCalls = [];
let reconcileStatus = "pending";
let reconcileCredited = false;
let reconcileSettled = false;
let failTopUpInfo = false;
let blockTopUpInfo = false;
let topUpInfoGate = createGate();
let checkoutOpened = true;
let checkoutOpenError = "";

beforeEach(() => {
    connectionState = "disconnected";
    startCalls = 0;
    connectionReads = 0;
    catalogReads = 0;
    failCatalogReads = 0;
    blockNextConnectionPoll = false;
    connectionPollGate.release();
    connectionPollGate = createGate();
    blockCuratedRemote = false;
    curatedGate.release();
    curatedGate = createGate();
    failCuratedRemote = false;
    failNpmSearch = false;
    balanceCny = "28.50";
    checkoutCalls = [];
    reconcileStatus = "pending";
    reconcileCredited = false;
    reconcileSettled = false;
    failTopUpInfo = false;
    blockTopUpInfo = false;
    topUpInfoGate.release();
    topUpInfoGate = createGate();
    checkoutOpened = true;
    checkoutOpenError = "";
});

before(async () => {
    const sandbox = await mkdtemp(join(tmpdir(), "beeftv-account-sidebar-"));
    let js, css, savedConfig;
    try {
        const fixture = "test/fixtures/account-sidebar-build.ts";
        await run(process.platform === "win32" ? "cmd.exe" : "bun", process.platform === "win32"
            ? ["/d", "/c", "bun", "--no-env-file", "run", fixture] : ["--no-env-file", "run", fixture], {
            cwd: new URL("../", import.meta.url),
            env: { ...process.env, ACCOUNT_SIDEBAR_FIXTURE_DIR: sandbox },
            timeout: 30000,
        });
        [js, css, savedConfig] = await Promise.all([
            readFile(join(sandbox, "account-sidebar-harness.js"), "utf8"),
            readFile(join(sandbox, "account-sidebar-harness.css"), "utf8"),
            readFile(join(sandbox, "model-config.json"), "utf8").then(JSON.parse),
        ]);
    } finally {
        await rm(sandbox, { recursive: true, force: true });
    }
    const ok = data => Response.json({ code: 0, data });
    const respond = async req => {
        const url = new URL(req.url, origin);
        const path = url.pathname;
        if (path === "/harness.js") return new Response(js, { headers: { "Content-Type": "application/javascript" } });
        if (path === "/harness.css") return new Response(css, { headers: { "Content-Type": "text/css" } });
        if (path === "/api/team/account/me") return ok({ user: { id: "fixture-account", login: "fixture", displayName: "测试团队账号" }, session: "", teams: [] });
        if (path.endsWith("/beeftv/connection/start")) {
            startCalls += 1;
            connectionState = "connected";
            return ok({
                state: connectionState,
                hasCredential: true,
                account: { id: "u-1", display_name: "测试账号", email: "tester@example.com" },
            });
        }
        if (path.endsWith("/beeftv/connection/topup/info")) {
            const snapshotBalance = balanceCny;
            if (blockTopUpInfo) {
                blockTopUpInfo = false;
                await topUpInfoGate.enter();
            }
            if (failTopUpInfo) {
                return Response.json({ code: 502, reason: "bad_gateway", msg: "充值配置服务暂不可用" }, { status: 502 });
            }
            return ok({
                currency: "CNY",
                enableOnlineTopup: true,
                payMethods: [
                    { type: "wxpay", name: "微信支付" },
                    { type: "alipay", name: "支付宝" },
                ],
                minTopup: 20,
                maxTopup: 100000,
                amountOptions: [50, 100, 200, 500],
                bonusEnabled: false,
                enableCardTopup: true,
                card: { paymentCurrency: "USD", creditCurrency: "CNY", minAmount: 5, maxAmount: 10000, usdCnyRate: "7.12" },
                balanceCny: snapshotBalance,
            });
        }
        if (path.endsWith("/beeftv/connection/topup/checkout")) {
            const body = JSON.parse(await text(req));
            checkoutCalls.push(body);
            const isCard = body.paymentMethod === "card";
            return ok({
                tradeNo: String(body.tradeNo || "ORD-TEST-100"),
                paymentMethod: String(body.paymentMethod || "wxpay"),
                amount: isCard ? { currency: "USD", value: String(body.amountUsd || "10.00") } : { currency: "CNY", value: `${Number(body.amount || 100).toFixed(2)}` },
                credit: isCard ? { currency: "CNY", value: "71.20" } : { currency: "CNY", value: `${Number(body.amount || 100).toFixed(2)}` },
                opened: checkoutOpened,
                openError: checkoutOpenError || undefined,
            });
        }
        if (path.endsWith("/beeftv/connection/topup/reconcile")) {
            if (reconcileStatus === "success" && (reconcileSettled || reconcileCredited)) balanceCny = "128.50";
            return ok({
                status: reconcileStatus,
                credited: reconcileCredited,
                settled: reconcileSettled,
                balanceCny,
                connection: {
                    state: "connected",
                    hasCredential: true,
                    balance: "available",
                    balanceCny,
                    account: { id: "u-1", display_name: "测试账号", email: "tester@example.com" },
                },
            });
        }
        if (path.endsWith("/beeftv/connection/cancel")) {
            connectionState = "cancelled";
            return ok({ state: connectionState, hasCredential: false });
        }
        if (path.endsWith("/beeftv/connection")) {
            connectionReads += 1;
            const snapshotState = connectionState;
            if (blockNextConnectionPoll) {
                blockNextConnectionPoll = false;
                await connectionPollGate.enter();
            }
            const hasRetainedCredential = snapshotState === "connected" || snapshotState === "catalog_failed" || snapshotState === "connection_error";
            return ok({
                state: snapshotState,
                hasCredential: hasRetainedCredential,
                balance: hasRetainedCredential ? "available" : "unknown",
                balanceCny: hasRetainedCredential ? balanceCny : undefined,
                catalogFailed: snapshotState === "catalog_failed" || snapshotState === "connection_error",
                account: hasRetainedCredential ? { id: "u-1", display_name: "测试账号", email: "tester@example.com" } : null,
            });
        }
        if (path.includes("model-config")) {
            if (req.method === "GET") {
                catalogReads += 1;
                if (failCatalogReads > 0) {
                    failCatalogReads -= 1;
                    return Response.json({ code: 500, msg: "Synthetic catalog failure" }, { status: 500 });
                }
                return ok({ config: savedConfig, revision: 1 });
            }
            return ok({ saved: true, revision: 2 });
        }
        if (path === "/api/plugins/market/curated") {
            if (url.searchParams.get("cached") === "1") {
                return ok({ items: [] });
            }
            if (blockCuratedRemote) {
                blockCuratedRemote = false;
                await curatedGate.enter();
            }
            if (failCuratedRemote) {
                return Response.json({ code: 502, msg: "测试推荐源暂不可用" }, { status: 502 });
            }
            return ok({
                items: [{ id: "demo-curated", packageName: "demo-curated", name: "精选演示插件", description: "用于验证冷启动加载态", version: "0.1.0", recommended: true }],
            });
        }
        if (path === "/api/plugins/market/search") {
            if (failNpmSearch) {
                return Response.json({ code: 502, msg: "社区搜索暂不可用" }, { status: 502 });
            }
            return ok({ items: [] });
        }
        if (path.startsWith("/api/")) return ok({ items: [], plugins: [], states: {} });
        return new Response('<html><meta name="viewport" content="width=device-width"><link rel="stylesheet" href="/harness.css"><div id="root"></div><script type="module" src="/harness.js"></script></html>', {
            headers: { "Content-Type": "text/html" },
        });
    };
    server = createServer(async (req, res) => {
        try {
            const response = await respond(req);
            const body = Buffer.from(await response.arrayBuffer());
            res.writeHead(response.status, Object.fromEntries(response.headers));
            res.end(body);
        } catch (error) {
            console.error(error);
            res.writeHead(500).end();
        }
    });
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    origin = `http://127.0.0.1:${server.address().port}`;
    const executablePath = [process.env.CHROME_PATH, "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"].find(path => path && existsSync(path));
    browser = await chromium.launch({ executablePath, headless: true, timeout: 20000 });
}, { timeout: 60000 });

after(async () => {
    connectionPollGate.release();
    curatedGate.release();
    topUpInfoGate.release();
    await browser?.close();
    if (server) await new Promise((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
}, { timeout: 30000 });

test("opening sidebar account modal never auto-starts OAuth; explicit login, changelog, and manual sync retry work", { timeout: 30000 }, async () => {
    failCatalogReads = 1;
    const page = await openPage();
    try {
        await page.emulateMedia({ reducedMotion: "reduce" });
        await page.goto(origin);
        await openBeefTVAccount(page);
        assert.equal(connectionReads, 1);
        const modal = page.locator(".account-settings-modal");
        await modal.waitFor();
        assert.equal(startCalls, 0);

        await modal.getByRole("button", { name: "通用设置" }).click();
        assert.equal((await modal.innerText()).includes(version), true);
        await modal.getByRole("button", { name: /查看更新日志/ }).click();
        const changelogDialog = page.locator(".app-changelog-modal .ant-modal");
        await changelogDialog.waitFor();
        assert.equal((await changelogDialog.innerText()).includes(version), true);
        await changelogDialog.locator(".ant-modal-close").click();
        await changelogDialog.waitFor({ state: "hidden" });

        await modal.getByRole("button", { name: "账号与余额" }).click();
        await modal.getByRole("button", { name: /^登\s*录$/ }).click();
        await modal.getByText("测试账号").waitFor();
        assert.equal(startCalls, 1);

        await modal.getByRole("button", { name: "模型", exact: true }).click();
        await modal.getByText("模型同步失败").waitFor();
        assert.equal(catalogReads, 1);

        await modal.getByRole("button", { name: "重试同步", exact: true }).click();
        await modal.getByText("已连接，模型已同步到本地").waitFor();
        assert.equal(catalogReads, 2);
    } finally {
        await page.close();
    }
});

test("catalog_failed keeps authenticated account identity/wallet and retries backend catalog finalize", { timeout: 30000 }, async () => {
    connectionState = "catalog_failed";
    const page = await openPage();
    try {
        await page.emulateMedia({ reducedMotion: "reduce" });
        await page.goto(origin);
        await openBeefTVAccount(page);

        const modal = page.locator(".account-settings-modal");
        await modal.waitFor();
        assert.equal(startCalls, 0);
        assert.equal(await modal.getByRole("button", { name: "余额与用量" }).isDisabled(), false);
        assert.equal((await modal.innerText()).includes("模型列表读取失败，请重试"), true);

        await modal.getByRole("button", { name: "模型", exact: true }).click();
        await modal.getByText("模型同步失败").waitFor();
        await modal.getByRole("button", { name: "重试同步", exact: true }).click();
        await modal.getByText("已连接，模型已同步到本地").waitFor();
        assert.equal(startCalls, 1);
    } finally {
        await page.close();
    }
});

test("connection_error with catalogFailed=true retries backend finalize from model tab", { timeout: 30000 }, async () => {
    connectionState = "connection_error";
    const page = await openPage();
    try {
        await page.emulateMedia({ reducedMotion: "reduce" });
        await page.goto(origin);
        await openBeefTVAccount(page);
        const modal = page.locator(".account-settings-modal");
        await modal.waitFor();
        await modal.getByRole("button", { name: "模型", exact: true }).click();
        await modal.getByText("模型同步失败").waitFor();
        await modal.getByRole("button", { name: "重试同步", exact: true }).click();
        await modal.getByText("已连接，模型已同步到本地").waitFor();
        assert.equal(startCalls, 1);
    } finally {
        await page.close();
    }
});

test("stale background poll cannot overwrite a newer connection action result", { timeout: 30000 }, async () => {
    connectionState = "pending";
    const page = await openPage();
    try {
        await page.emulateMedia({ reducedMotion: "reduce" });
        await page.goto(origin);
        await openBeefTVAccount(page);
        const modal = page.locator(".account-settings-modal");
        await modal.waitFor();

        blockNextConnectionPoll = true;
        await connectionPollGate.entered;

        await modal.getByRole("button", { name: "取消本次登录", exact: true }).click();
        await modal.getByText("已取消本次连接").waitFor();

        connectionPollGate.release();
        await page.waitForTimeout(250);
        assert.equal((await modal.innerText()).includes("已取消本次连接"), true);
        assert.equal((await modal.innerText()).includes("请在浏览器中确认授权"), false);
    } finally {
        await page.close();
    }
});

test("collapsing sidebar resets expanded social links without stealing focus from the collapse button", { timeout: 30000 }, async () => {
    const page = await openPage();
    try {
        await page.emulateMedia({ reducedMotion: "reduce" });
        await page.goto(origin);
        await page.getByRole("button", { name: "联系我们" }).click();
        await page.getByRole("button", { name: "收起联系方式" }).waitFor();

        const collapseBtn = page.getByRole("button", { name: "切换侧栏收起" });
        await collapseBtn.click();
        assert.equal(await collapseBtn.evaluate((el) => document.activeElement === el), true);

        await collapseBtn.click();
        const contactBtn = page.getByRole("button", { name: "联系我们" });
        assert.equal(await contactBtn.getAttribute("aria-expanded"), "false");
    } finally {
        await page.close();
    }
});

test("plugin market keeps loading on empty cache, clears curated error after recovery, and isolates npm search errors", { timeout: 30000 }, async () => {
    blockCuratedRemote = true;
    const page = await openPage();
    try {
        await page.goto(new URL("/market", origin).toString());
        await curatedGate.entered;
        await page.getByText("正在读取插件…").waitFor();
        assert.equal((await page.locator(".plugin-market").innerText()).includes("暂无推荐插件"), false);

        curatedGate.release();
        await page.getByText("精选演示插件").waitFor();

        failCuratedRemote = true;
        await page.getByRole("combobox", { name: "安装下载源" }).click();
        await page.locator(".ant-select-item-option-content").filter({ hasText: /npmjs\.org/ }).click();
        await page.getByRole("alert").filter({ hasText: "测试推荐源暂不可用" }).waitFor();

        failCuratedRemote = false;
        await page.getByRole("combobox", { name: "安装下载源" }).click();
        await page.locator(".ant-select-item-option-content").filter({ hasText: /npmmirror/ }).click();
        await page.waitForFunction(() => !document.querySelector('[role="alert"]'));
        assert.equal((await page.locator(".plugin-market").innerText()).includes("精选演示插件"), true);

        failNpmSearch = true;
        await page.getByTestId("market-tab-npm").click();
        await page.getByTestId("market-npm-search-button").click();
        await page.getByRole("alert").filter({ hasText: "社区搜索暂不可用" }).waitFor();

        await page.getByTestId("market-tab-curated").click();
        await page.waitForFunction(() => !document.querySelector('[role="alert"]'));
        assert.equal((await page.locator(".plugin-market").innerText()).includes("精选演示插件"), true);
    } finally {
        await page.close();
    }
});

test("account balance pane shows live balance, switches CNY/USD methods cleanly, and updates balance after checkout reconciliation", { timeout: 30000 }, async () => {
    connectionState = "connected";
    const page = await openPage();
    try {
        await page.emulateMedia({ reducedMotion: "reduce" });
        await page.goto(origin);
        await openBeefTVAccount(page);
        const modal = page.locator(".account-settings-modal");
        await modal.waitFor();
        await modal.getByText("¥ 28.50").waitFor();
        assert.equal((await modal.innerText()).includes("暂未开放"), false);

        await modal.getByRole("button", { name: "国际银行卡" }).click();
        await modal.getByText("预计到账 ¥ 71.20").waitFor();

        await modal.getByRole("button", { name: "通用设置" }).click();
        await modal.locator(".account-appearance-control").getByText("深色").click();
        await modal.getByRole("button", { name: "账号与余额" }).click();
        await modal.getByRole("button", { name: "国际银行卡" }).click();
        await modal.getByText("预计到账 ¥ 71.20").waitFor();

        const readRechargeCtaStyle = () => modal.locator(".account-recharge-total").evaluate((row) => {
            const label = row.querySelector("div > span");
            const hint = row.querySelector(".account-recharge-hint");
            const amount = row.querySelector("div > strong");
            const button = row.querySelector("button.ant-btn-primary");
            const innerSpan = button.querySelector("span") || button;
            const probe = document.createElement("span");
            probe.style.color = "var(--muted-foreground)";
            row.appendChild(probe);
            const mutedColor = getComputedStyle(probe).color;
            probe.remove();
            const buttonStyle = getComputedStyle(button);
            return {
                hasProductOverlays: document.body.classList.contains("app-product-overlays"),
                mutedColor,
                labelColor: getComputedStyle(label).color,
                hintColor: getComputedStyle(hint).color,
                amountColor: getComputedStyle(amount).color,
                buttonBg: buttonStyle.backgroundColor,
                buttonColor: buttonStyle.color,
                innerSpanColor: getComputedStyle(innerSpan).color,
                height: buttonStyle.height,
            };
        });
        const waitRechargeButtonBg = async (expected) => {
            await page.waitForFunction(
                (target) => {
                    const btn = document.querySelector(".account-settings-modal .account-recharge-total button.ant-btn-primary");
                    return Boolean(btn && getComputedStyle(btn).backgroundColor === target);
                },
                expected,
                { timeout: 2000 },
            );
            assert.equal((await readRechargeCtaStyle()).buttonBg, expected);
        };

        const rechargeButton = modal.getByRole("button", { name: /^充\s*值$/ });
        await waitRechargeButtonBg("rgb(245, 245, 245)");
        const darkCta = await readRechargeCtaStyle();
        assert.equal(darkCta.hasProductOverlays, true);
        assert.equal(darkCta.buttonBg, "rgb(245, 245, 245)");
        assert.equal(darkCta.buttonColor, "rgb(19, 19, 19)");
        assert.equal(darkCta.innerSpanColor, "rgb(19, 19, 19)");
        assert.equal(darkCta.labelColor, darkCta.mutedColor);
        assert.equal(darkCta.hintColor, darkCta.mutedColor);
        assert.notEqual(darkCta.labelColor, darkCta.amountColor);
        assert.equal(darkCta.height, "40px");

        const moveOffButtonInsideModal = async () => {
            const box = await modal.locator(".account-balance-value").boundingBox();
            await page.mouse.move((box?.x ?? 260) + 12, (box?.y ?? 160) + 12);
        };

        await rechargeButton.hover();
        await waitRechargeButtonBg("rgb(255, 255, 255)");
        await page.mouse.down();
        await waitRechargeButtonBg("rgb(229, 229, 229)");
        await moveOffButtonInsideModal();
        await page.mouse.up();

        await modal.getByRole("button", { name: "通用设置" }).click();
        await modal.locator(".account-appearance-control").getByText("浅色").click();
        await modal.getByRole("button", { name: "账号与余额" }).click();
        await modal.getByRole("button", { name: "国际银行卡" }).click();
        await modal.getByText("预计到账 ¥ 71.20").waitFor();

        await waitRechargeButtonBg("rgb(23, 23, 23)");
        const lightCta = await readRechargeCtaStyle();
        assert.equal(lightCta.buttonBg, "rgb(23, 23, 23)");
        assert.equal(lightCta.buttonColor, "rgb(255, 255, 255)");
        assert.equal(lightCta.innerSpanColor, "rgb(255, 255, 255)");
        assert.equal(lightCta.labelColor, lightCta.mutedColor);
        assert.equal(lightCta.hintColor, lightCta.mutedColor);
        assert.notEqual(lightCta.labelColor, lightCta.amountColor);
        assert.equal(lightCta.height, "40px");

        await rechargeButton.hover();
        await waitRechargeButtonBg("rgb(48, 48, 48)");
        await page.mouse.down();
        await waitRechargeButtonBg("rgb(64, 64, 64)");
        await moveOffButtonInsideModal();
        await page.mouse.up();

        await page.evaluate(() => {
            window.__setTestSkin?.({
                light: { primary: "#2563eb", primaryHover: "#1d4ed8", primaryActive: "#1e40af", primaryForeground: "#ffffff" },
            });
        });
        await waitRechargeButtonBg("rgb(37, 99, 235)");
        const skinCta = await readRechargeCtaStyle();
        assert.equal(skinCta.buttonBg, "rgb(37, 99, 235)");
        assert.equal(skinCta.buttonColor, "rgb(255, 255, 255)");
        assert.equal(skinCta.innerSpanColor, "rgb(255, 255, 255)");
        await rechargeButton.hover();
        await waitRechargeButtonBg("rgb(29, 78, 216)");
        await page.mouse.down();
        await waitRechargeButtonBg("rgb(30, 64, 175)");
        assert.equal((await readRechargeCtaStyle()).innerSpanColor, "rgb(255, 255, 255)");
        await moveOffButtonInsideModal();
        await page.mouse.up();
        await page.evaluate(() => {
            window.__setTestSkin?.(null);
        });
        await waitRechargeButtonBg("rgb(23, 23, 23)");

        await modal.getByRole("button", { name: "国际银行卡" }).focus();
        await page.keyboard.press("Tab");
        assert.deepEqual(await rechargeButton.evaluate((btn) => {
            const style = getComputedStyle(btn);
            return {
                focusVisible: btn.matches(":focus-visible"),
                outlineWidth: style.outlineWidth,
                outlineStyle: style.outlineStyle,
            };
        }), {
            focusVisible: true,
            outlineWidth: "2px",
            outlineStyle: "solid",
        });

        await modal.getByRole("button", { name: "微信支付" }).click();
        await modal.getByRole("button", { name: /^充\s*值$/ }).click();
        const checkoutDialog = page.locator(".account-checkout-modal");
        await checkoutDialog.waitFor();
        await checkoutDialog.getByRole("button", { name: "返回修改" }).focus();
        await page.keyboard.press("Tab");
        const checkoutActionStyle = await checkoutDialog.locator(".account-checkout-actions").evaluate((row) => {
            const buttons = Array.from(row.querySelectorAll("button.ant-btn"));
            const secondary = buttons[0];
            const primary = row.querySelector("button.ant-btn-primary");
            const primaryStyle = getComputedStyle(primary);
            return {
                secondaryHeight: getComputedStyle(secondary).height,
                primaryHeight: primaryStyle.height,
                primaryBg: primaryStyle.backgroundColor,
                primaryColor: primaryStyle.color,
                primaryFocusVisible: primary.matches(":focus-visible"),
                primaryOutlineWidth: primaryStyle.outlineWidth,
                primaryOutlineStyle: primaryStyle.outlineStyle,
            };
        });
        assert.deepEqual(checkoutActionStyle, {
            secondaryHeight: "40px",
            primaryHeight: "40px",
            primaryBg: "rgb(23, 23, 23)",
            primaryColor: "rgb(255, 255, 255)",
            primaryFocusVisible: true,
            primaryOutlineWidth: "2px",
            primaryOutlineStyle: "solid",
        });
        await checkoutDialog.getByRole("button", { name: /^立\s*即\s*支\s*付$/ }).click();

        await checkoutDialog.getByText("ORD-TEST-100").waitFor();
        assert.deepEqual(checkoutCalls, [{ paymentMethod: "wxpay", amount: 100 }]);

        reconcileStatus = "success";
        reconcileCredited = true;
        reconcileSettled = true;
        await checkoutDialog.getByRole("button", { name: "我已完成支付" }).click();
        await checkoutDialog.waitFor({ state: "hidden" });
        await modal.getByText("¥ 128.50").waitFor();
    } finally {
        await page.close();
    }
});

test("topup info failure blocks unverified payment submission until retried; card checkout preserves pending order across dismiss and settles via webhook flag", { timeout: 30000 }, async () => {
    connectionState = "connected";
    failTopUpInfo = true;
    checkoutOpened = false;
    checkoutOpenError = "无法自动打开系统浏览器，请点击“重新打开支付页”继续付款";
    const page = await openPage();
    try {
        await page.emulateMedia({ reducedMotion: "reduce" });
        await page.goto(origin);
        await openBeefTVAccount(page);
        const modal = page.locator(".account-settings-modal");
        await modal.waitFor();

        await modal.getByRole("alert").filter({ hasText: "充值配置读取失败" }).waitFor();
        assert.equal(await modal.getByRole("button", { name: /^充\s*值$/ }).isDisabled(), true);
        const disabledStyle = await modal.locator(".account-recharge-total button.ant-btn-primary").evaluate((button) => {
            const style = getComputedStyle(button);
            return { bg: style.backgroundColor, color: style.color };
        });
        assert.deepEqual(disabledStyle, {
            bg: "rgba(255, 255, 255, 0.06)",
            color: "rgba(255, 255, 255, 0.38)",
        });
        assert.equal(await modal.getByRole("button", { name: "微信支付" }).count(), 0);

        failTopUpInfo = false;
        await modal.getByRole("button", { name: /^重\s*试$/ }).click();
        await modal.getByRole("button", { name: "国际银行卡" }).waitFor();
        assert.equal(await modal.getByRole("button", { name: /^充\s*值$/ }).isDisabled(), false);

        await modal.getByRole("button", { name: "国际银行卡" }).click();
        await modal.getByText("预计到账 ¥ 71.20").waitFor();
        await modal.getByRole("button", { name: /^充\s*值$/ }).click();

        const checkoutDialog = page.locator(".account-checkout-modal");
        await checkoutDialog.waitFor();
        await checkoutDialog.getByRole("button", { name: /^立\s*即\s*支\s*付$/ }).click();
        await checkoutDialog.getByText("ORD-TEST-100").waitFor();
        assert.equal((await checkoutDialog.innerText()).includes("无法自动打开系统浏览器"), true);
        assert.deepEqual(checkoutCalls, [{ paymentMethod: "card", amountUsd: "10.00" }]);

        await checkoutDialog.getByRole("button", { name: "稍后查看" }).click();
        await checkoutDialog.waitFor({ state: "hidden" });
        await modal.getByText("待确认订单 ORD-TEST-100").waitFor();
        assert.equal(await modal.getByRole("button", { name: /^充\s*值$/ }).isDisabled(), true);

        checkoutOpened = true;
        checkoutOpenError = "";
        await modal.getByRole("button", { name: "继续查看" }).click();
        await checkoutDialog.waitFor();
        await page.setViewportSize({ width: 360, height: 740 });
        const mobileFooterOverflow = await checkoutDialog.evaluate((dialog) => {
            const container = dialog.querySelector(".ant-modal-container");
            const containerRect = container.getBoundingClientRect();
            const buttons = Array.from(dialog.querySelectorAll(".account-checkout-actions button.ant-btn"));
            return {
                scrollOverflow: container.scrollWidth > container.clientWidth,
                outsideBounds: buttons.some((btn) => {
                    const rect = btn.getBoundingClientRect();
                    return rect.left < containerRect.left - 1 || rect.right > containerRect.right + 1;
                }),
            };
        });
        assert.deepEqual(mobileFooterOverflow, { scrollOverflow: false, outsideBounds: false });
        await page.setViewportSize({ width: 960, height: 760 });
        const reopened = page.waitForResponse(response => response.url().endsWith("/beeftv/connection/topup/checkout") && response.request().method() === "POST");
        await checkoutDialog.getByRole("button", { name: "重新打开支付页" }).click();
        assert.equal((await reopened).ok(), true);
        assert.deepEqual(checkoutCalls, [
            { paymentMethod: "card", amountUsd: "10.00" },
            { paymentMethod: "card", tradeNo: "ORD-TEST-100" },
        ]);

        // Simulate webhook already settled (credited=false, settled=true).
        reconcileStatus = "success";
        reconcileCredited = false;
        reconcileSettled = true;
        await checkoutDialog.getByRole("button", { name: "我已完成支付" }).click();
        await checkoutDialog.waitFor({ state: "hidden" });
        await modal.getByText("¥ 128.50").waitFor();
        assert.equal(await modal.getByText("待确认订单 ORD-TEST-100").count(), 0);
    } finally {
        await page.close();
    }
});

test("slow topup/info response cannot overwrite a newer reconciled balance from a restored pending order", { timeout: 30000 }, async () => {
    connectionState = "connected";
    blockTopUpInfo = true;
    reconcileStatus = "success";
    reconcileCredited = true;
    reconcileSettled = true;
    const page = await openPage();
    try {
        await page.addInitScript(() => {
            window.sessionStorage.setItem("beeftv:pending-topup:u-1", JSON.stringify({
                tradeNo: "ORD-RESTORED-1",
                paymentMethod: "wxpay",
                amount: { currency: "CNY", value: "100.00" },
                credit: { currency: "CNY", value: "100.00" },
                opened: true,
            }));
        });
        await page.goto(origin);
        await openBeefTVAccount(page);
        const modal = page.locator(".account-settings-modal");
        await modal.waitFor();

        await topUpInfoGate.entered;
        await modal.getByText("待确认订单 ORD-RESTORED-1").waitFor();
        await modal.getByRole("button", { name: "继续查看" }).click();
        const checkoutDialog = page.locator(".account-checkout-modal");
        await checkoutDialog.waitFor();
        await checkoutDialog.getByRole("button", { name: "我已完成支付" }).click();
        await checkoutDialog.waitFor({ state: "hidden" });
        await modal.getByText("¥ 128.50").waitFor();

        topUpInfoGate.release();
        await modal.getByRole("button", { name: "微信支付" }).waitFor();
        await page.waitForTimeout(200);
        assert.equal((await modal.innerText()).includes("¥ 128.50"), true);
        assert.equal((await modal.innerText()).includes("¥ 28.50"), false);
    } finally {
        await page.close();
    }
});
