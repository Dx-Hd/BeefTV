import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { chromium } from "playwright";

// 仅使用本次测试专用的空工作区，首个注册账号需要能安装和管理测试插件。
const origin = process.env.SKILL_FIXTURE_URL;

function testPackage() {
    const dir = mkdtempSync(join(tmpdir(), "beeftv-browser-plugin-"));
    try {
        const root = join(dir, "package");
        mkdirSync(root);
        writeFileSync(join(root, "package.json"), JSON.stringify({
            name: "beeftv-plugin-browser-test", version: "1.0.0",
            beeftv: { name: "场记板测试", client: "./main.js" },
        }));
        writeFileSync(join(root, "version.js"), "export const version = '1.0.0'");
        writeFileSync(join(root, "main.js"), [
            "import {version} from './version.js'",
            "export function activate() {",
            "  document.body.dataset.beefTestPlugin = version",
            "  return () => { delete document.body.dataset.beefTestPlugin }",
            "}",
        ].join("\n"));
        return execFileSync("tar", ["-czf", "-", "package"], { cwd: dir });
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

test("技能入口、详情、原始文件和同源网页插件实际加载、停用与恢复", { skip: !origin, timeout: 120000 }, async () => {
    assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/);
    const browser = await chromium.launch({ headless: true });
    try {
        const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
        await context.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
        const post = async (path, options) => {
            const response = await context.request.post(origin + "/api" + path, options);
            assert.equal(response.status(), 200, path);
            const result = await response.json();
            assert.equal(result.code, 0, path);
            return result.data;
        };
        const { session, user } = await post("/team/register", {
            data: { login: "browser-" + randomUUID().slice(0, 8), password: randomUUID(), displayName: "浏览器测试" },
        });
        const headers = { Authorization: "Bearer " + session };
        const { skill } = await post("/skills", { headers,
            data: { skillName: "镜头检查", description: "本地测试", instruction: "留意景别变化", isPrivate: true },
        });
        await post("/plugins", { headers, multipart: {
            file: { name: "web.tgz", mimeType: "application/gzip", buffer: testPackage() },
        } });
        const page = await context.newPage();
        page.setDefaultTimeout(20000);
        const errors = [];
        page.on("pageerror", e => errors.push(e.message));
        const dismissIntro = async () => {
            const later = page.getByRole("button", { name: /^稍\s*后$/ });
            if (await later.isVisible()) await later.click();
        };
        await page.goto(origin + "/skill");
        await page.waitForURL(origin + "/skills");
        const mine = page.getByText("我的技能", { exact: true });
        await mine.waitFor();
        await page.locator("body[data-beef-test-plugin='1.0.0']").waitFor();
        await dismissIntro();
        await mine.click();
        await page.getByText("镜头检查", { exact: true }).click();
        await page.getByText("留意景别变化", { exact: true }).first().waitFor();
        const raw = origin + "/api/skills/" + skill.skillId + "/file/raw?path=SKILL.md&account=";
        const file = await context.request.get(raw + encodeURIComponent(user.id));
        assert.equal(file.status(), 200);
        assert.equal(await file.text(), "留意景别变化");
        assert.equal((await context.request.get(raw + "another")).status(), 409);

        await page.goto(origin + "/plugins");
        const disable = page.getByLabel("场记板测试，当前已启用，点击停用");
        await disable.waitFor();
        await dismissIntro();
        await disable.click();
        await page.locator("body:not([data-beef-test-plugin])").waitFor();
        await page.reload();
        const enable = page.getByLabel("场记板测试，当前已停用，点击启用");
        await enable.waitFor();
        await dismissIntro();
        assert.equal(await page.locator("body").getAttribute("data-beef-test-plugin"), null);
        await enable.click();
        await page.locator("body[data-beef-test-plugin='1.0.0']").waitFor();
        await page.goto(origin + "/skills/reference");
        await page.waitForURL(origin + "/");
        assert.deepEqual(errors, []);
    } finally {
        await browser.close();
    }
});
