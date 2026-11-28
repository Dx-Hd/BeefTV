import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { test } from "node:test";
import { strToU8, zipSync } from "fflate";
import { chromium } from "playwright";

const origin = process.env.TEAM_UNIFIED_FIXTURE_URL;
const imageBytes = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a9yQAAAAASUVORK5CYII=", "base64");
const projectId = "storyboard-project";
const sourceId = "storyboard-source";
const acceptanceFile = process.env.STORYBOARD_IMPORT_ACCEPTANCE;
const acceptance = acceptanceFile ? JSON.parse(readFileSync(acceptanceFile, "utf8")) : undefined;
const modelKey = acceptance?.modelKey || "fixture::video";
const narrow = process.env.STORYBOARD_IMPORT_NARROW === "1";
const ratio = narrow ? "9:16" : "16:9";

function xmlText(value) {
    return String(value).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function workbook(name, sheetName, rows) {
    const main = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const office = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const cells = rows.map((row, j) => "<row r='" + (j + 1) + "'>" + row.map((value, i) => {
        const ref = String.fromCharCode(65 + i) + (j + 1);
        return typeof value === "number"
            ? "<c r='" + ref + "'><v>" + value + "</v></c>"
            : "<c r='" + ref + "' t='inlineStr'><is><t xml:space='preserve'>" + xmlText(value) + "</t></is></c>";
    }).join("") + "</row>").join("");
    const archive = zipSync({
        "xl/workbook.xml": strToU8("<workbook xmlns='" + main + "' xmlns:r='" + office + "'><sheets><sheet name='" + sheetName + "' sheetId='1' r:id='rId1'/></sheets></workbook>"),
        "xl/_rels/workbook.xml.rels": strToU8("<Relationships xmlns='http://schemas.openxmlformats.org/package/2006/relationships'><Relationship Id='rId1' Type='" + office + "/worksheet' Target='/xl/worksheets/sheet1.xml'/></Relationships>"),
        "xl/worksheets/sheet1.xml": strToU8("<worksheet xmlns='" + main + "'><sheetData>" + cells + "</sheetData></worksheet>"),
    });
    return { name, mimeType: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", buffer: Buffer.from(archive) };
}

const parts = acceptance?.parts || Array.from({ length: 9 }, (_, index) => ({
    shots: index === 2 ? "02-09、02-09A、02-09B" : "02-0" + (index + 1),
    duration: index === 8 ? 8.5 : 12,
    prompt: "  第 " + (index + 1) + " 段提示词\n保留换行、<镜头> & 原文。  ",
    dialogue: "台词 " + (index + 1),
    plot: "",
}));
const scriptFile = acceptance ? {
    name: acceptance.fileName, mimeType: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    buffer: readFileSync(path.join(path.dirname(acceptanceFile), acceptance.fileName)),
} : workbook("分镜样表.xlsx", "逐PART提示词", [
    ["集号", "PART", "原镜号范围", "时长（秒）", "完整提示词", "台词"],
    [1, 1, "01-01", 9, "第 1 集不应写入", ""],
    ...parts.map((part, index) => [2, index + 1, part.shots, part.duration, part.prompt, part.dialogue]),
]);
const assetFile = workbook("素材清单样表.xlsx", "按PART核对", [
    ["集号", "PART", "资产编号", "资产名称", "assetId", "resourceId", "匹配状态"],
    [2, "PART01", "R002-00", "测试人物", "image-a", "resource-a", "已入库"],
    [2, "PART01", "D001-01", "测试道具", "image-b", "resource-b", "已入库"],
    [2, "PART01", "R001-00", "待选造型", "image-a", "resource-a", "待确认"],
    [2, "PART01", "S001-00", "新素材", "", "", "待上传"],
    [2, "PART02", "D001-01", "测试道具", "image-b", "resource-b", "已入库"],
    [2, "PART02", "D009-00", "冲突的 ID", "image-b", "resource-a", "已入库"],
]);

test("团队画布从 Excel 创建一集分镜，按原顺序关联参考图并去重", { skip: !origin, timeout: 150000 }, async () => {
    const browser = await chromium.launch({ headless: true });
    const context = await browser.newContext({
        viewport: narrow ? { width: 390, height: 844 } : { width: 1280, height: 900 },
        colorScheme: narrow ? "light" : "dark",
    });
    if (narrow) await context.addInitScript(() => localStorage.setItem("infinite-canvas:theme_store", JSON.stringify({ state: { theme: "light", preference: "light" }, version: 0 })));
    const page = await context.newPage();
    page.setDefaultTimeout(15000);
    const member = { id: "editor", teamId: "storyboard-team", login: "fixture", displayName: "测试编辑", role: "editor", active: true };
    const canvas = { id: sourceId, projectId, title: "导入前画布", revision: 1, nodes: [], connections: [] };
    const documents = new Map([[canvas.id, canvas]]);
    const createWrites = [];
    const assignmentWrites = [];
    const uploadWrites = [];
    const assetWrites = [];
    const unexpectedWrites = [];
    const image = id => ({ id, kind: "image", width: 1, height: 1, mimeType: "image/png", size: imageBytes.length });
    const images = acceptance ? acceptance.assets.map(item => ({
        id: item.resourceId, kind: "image", width: item.width, height: item.height, mimeType: item.mimeType, size: item.bytes,
    })) : [image("resource-a"), image("resource-b")];
    const asset = (id, fileName, resourceId) => ({ id, kind: "image", title: fileName, data: { storageKey: "resource:" + resourceId, mimeType: "image/png", width: 1, height: 1 } });
    const assets = acceptance ? acceptance.assets.map(item => ({
        id: item.id, kind: "image", title: item.title,
        data: { storageKey: "resource:" + item.resourceId, width: item.width, height: item.height, mimeType: item.mimeType },
    })) : [asset("image-a", "R002-00.png", "resource-a"), asset("image-b", "D001-01.png", "resource-b")];
    await context.route("**/*", async route => {
        const request = route.request();
        const { origin: destination, pathname } = new URL(request.url());
        if (destination !== origin) return route.abort();
        if (!pathname.startsWith("/api/")) return route.continue();
        const method = request.method();
        const reply = data => route.fulfill({ json: { code: 0, data, msg: "ok" } });
        const missing = () => route.fulfill({ status: 404, json: { code: 404, msg: "记录不存在" } });
        if (pathname === "/api/team/login") return reply({ member, session: "fixture-session" });
        if (pathname === "/api/team/me") return reply(member);
        if (pathname === "/api/team/points") return reply({ account: { balance: 0 }, events: [] });
        if (pathname === "/api/team/projects") return reply([{ id: projectId, name: "试验项目", revision: 1, canvasCount: 1, status: "active" }]);
        if (pathname === "/api/team/models") return reply({ models: [{ modelKey, capability: "video", protocol: "video", displayName: "试验视频模型" }] });
        if (pathname === "/api/team/text-models") return reply({ models: [] });
        if (["/api/team/points/usage", "/api/team/point-rates", "/api/team/image-point-rates", "/api/team/audio-point-rates"].includes(pathname)) return reply([]);
        if (pathname === "/api/team/assets" && method === "GET") return reply(assets);
        if (pathname === "/api/team/assets" && method === "POST") {
            const { document } = request.postDataJSON();
            assetWrites.push(document.id);
            assets.push(document);
            return reply({ id: document.id });
        }
        if (pathname.startsWith("/api/team/assets/")) {
            const document = assets.find(item => pathname.endsWith("/" + item.id));
            return document ? reply(document) : missing();
        }
        if (pathname === "/api/team/resources" && method === "GET") return reply(images);
        if (pathname === "/api/team/resources" && method === "POST") {
            uploadWrites.push(request.headers()["x-idempotency-key"]);
            const media = image("resource-new");
            images.push(media);
            return reply(media);
        }
        if (pathname.startsWith("/api/team/resources/") && pathname.endsWith("/file")) {
            const item = acceptance?.assets.find(candidate => pathname === "/api/team/resources/" + candidate.resourceId + "/file");
            if (item) return route.fulfill({ contentType: item.mimeType, path: item.file });
            return route.fulfill({ contentType: "image/png", body: imageBytes });
        }
        if (pathname === "/api/team/canvases" && method === "GET") return reply(Array.from(documents.values()));
        if (pathname === "/api/team/canvases" && method === "POST") {
            const { document } = request.postDataJSON();
            assert.equal(documents.has(document.id), false);
            createWrites.push(document.id);
            documents.set(document.id, { ...document, revision: 1 });
            return route.abort("failed");
        }
        if (pathname.startsWith("/api/team/canvases/")) {
            const [id, action] = pathname.slice("/api/team/canvases/".length).split("/");
            const current = documents.get(id);
            if (!current) return missing();
            if (!action && method === "GET") return reply(current);
            if (!action && method === "PUT") {
                const { revision, document } = request.postDataJSON();
                assert.equal(revision, current.revision);
                const updated = { ...current, ...document, revision: current.revision + 1 };
                documents.set(id, updated);
                return reply({ document: updated });
            }
            if (action === "revision") return reply({ revision: current.revision });
            if (action === "project" && method === "PUT") {
                const body = request.postDataJSON();
                assert.equal(body.projectId, projectId);
                assert.equal(body.revision, current.revision);
                assignmentWrites.push(id);
                const assigned = { ...current, projectId, revision: current.revision + 1 };
                documents.set(id, assigned);
                return reply(assigned);
            }
        }
        if (method !== "GET") unexpectedWrites.push(method + " " + pathname);
        return missing();
    });
    try {
        await page.goto(origin + "/team.html");
        await page.getByRole("button", { name: "按团队编号登录", exact: true }).click();
        await page.getByLabel("团队编号").fill(member.teamId);
        await page.getByLabel("成员账号").fill(member.login);
        await page.getByLabel("密码").fill("fixture-password");
        await page.getByRole("button", { name: /^登\s*录$/ }).click();
        await page.getByRole("listitem").filter({ hasText: canvas.title }).getByRole("button", { name: "打开", exact: true }).click();
        const frame = page.frameLocator('iframe[title="团队画布"]');
        const openPreview = async () => {
            await frame.locator("[data-canvas-editor]").waitFor();
            if (narrow) {
                const exitFocus = frame.getByRole("button", { name: "退出专注模式", exact: true });
                if (await exitFocus.isVisible()) await exitFocus.click();
                const closeAssistant = frame.getByRole("button", { name: "关闭 Agent", exact: true });
                if (await closeAssistant.isVisible()) await closeAssistant.click();
                const toolbar = await frame.locator(".canvas-topbar").boundingBox();
                for (const name of ["工作流", "Agent", "版本记录"]) {
                    const button = await frame.locator(".canvas-topbar-tools-cluster").getByRole("button", { name, exact: true }).boundingBox();
                    assert.ok(button && button.x >= toolbar.x && button.x + button.width <= toolbar.x + toolbar.width, name);
                }
            }
            await frame.getByRole("button", { name: "打开画布菜单" }).click();
            await frame.getByRole("menuitem", { name: "导入分镜表" }).click();
            const dialog = frame.getByRole("dialog", { name: "导入分镜表" });
            await dialog.locator('input[type="file"]').nth(0).setInputFiles(scriptFile);
            if (!acceptance) {
                await dialog.getByRole("combobox", { name: "剧集" }).selectOption({ label: "第02集" });
                await dialog.locator('input[type="file"]').nth(1).setInputFiles(assetFile);
                await dialog.locator('input[type="file"]').nth(2).setInputFiles({ name: "S001-00.png", mimeType: "image/png", buffer: imageBytes });
            }
            await dialog.getByRole("combobox", { name: "视频模型" }).selectOption(modelKey);
            await dialog.getByRole("combobox", { name: "画幅" }).selectOption(ratio);
            await dialog.getByRole("combobox", { name: "分辨率" }).selectOption("720p");
            await dialog.getByRole("button", { name: "预览匹配" }).click();
            await dialog.getByText("第02集 · 分镜（9 个 PART）", { exact: true }).waitFor();
            if (!acceptance) await dialog.getByRole("spinbutton", { name: "PART09 视频输出时长" }).fill("9");
            return dialog;
        };
        const dialog = await openPreview();
        const rowGeometry = await dialog.getByRole("table").evaluate(table => {
            const headers = [...table.querySelectorAll("thead th")].slice(0, 3);
            const cells = [...table.querySelectorAll("tbody tr:first-child td")];
            const bounds = cell => cell.getBoundingClientRect();
            return {
                columnOffsets: headers.map((header, index) => bounds(header).left - bounds(cells[index]).left),
                headerHeights: headers.map(header => bounds(header).height),
                referencesOnNextLine: bounds(cells[3]).top > bounds(cells[0]).top,
            };
        });
        assert.deepEqual(rowGeometry.columnOffsets, [0, 0, 0]);
        assert.equal(new Set(rowGeometry.headerHeights).size, 1);
        assert.equal(rowGeometry.referencesOnNextLine, narrow);
        if (!acceptance) {
            await dialog.getByText("R001-00 · 待确认", { exact: true }).waitFor();
            await dialog.getByText("D009-00 · 素材 ID 与当前团队库不符或不唯一", { exact: true }).waitFor();
        }
        assert.deepEqual([createWrites.length, uploadWrites.length, assetWrites.length], [0, 0, 0]);
        if (process.env.STORYBOARD_IMPORT_SCREENSHOT) await page.screenshot({ path: process.env.STORYBOARD_IMPORT_SCREENSHOT });
        const submit = () => frame.locator(".ant-modal-footer").getByText("创建画布", { exact: true }).filter({ visible: true }).click();
        await submit();
        await dialog.waitFor({ state: "hidden" });
        await frame.getByText("PART 分镜", { exact: true }).first().waitFor();
        assert.equal(createWrites.length, 1);
        assert.deepEqual(assignmentWrites, createWrites);
        const expectedUploads = acceptance ? 0 : 1;
        assert.equal(uploadWrites.length, expectedUploads);
        assert.equal(assetWrites.length, expectedUploads);
        const saved = documents.get(createWrites[0]);
        assert.equal(saved.projectId, projectId);
        const script = saved.nodes.find(node => node.type === "script");
        const videos = saved.nodes.filter(node => node.type === "video");
        const rows = script.metadata.storyboard.rows;
        assert.equal(videos.length, 9);
        assert.deepEqual(rows.map(row => [row.sourceShotNumbers, row.videoMotionPrompt, row.durationSeconds, row.dialogue, row.plotDescription]),
            parts.map(part => [part.shots, part.prompt, part.duration, part.dialogue, part.plot]));
        assert.deepEqual(videos.map(node => node.metadata.composerContent), parts.map(part => part.prompt));
        assert.deepEqual(videos.map(node => [node.metadata.model, node.metadata.size, node.metadata.vquality]), parts.map(() => [modelKey, ratio, "720p"]));
        assert.equal(videos[0].position.x, videos[3].position.x);
        assert.equal(videos[0].position.y, videos[2].position.y);
        for (const [index, a] of saved.nodes.entries()) {
            for (const b of saved.nodes.slice(index + 1)) {
                const separated = a.position.x + a.width <= b.position.x || b.position.x + b.width <= a.position.x
                    || a.position.y + a.height <= b.position.y || b.position.y + b.height <= a.position.y;
                assert.ok(separated, a.id + " 与 " + b.id + " 重叠");
            }
        }
        assert.equal(videos[8].metadata.seconds, "9");
        const referenceIds = videos.map(video => saved.connections.filter(edge => edge.toNodeId === video.id && edge.relation === "storyboard-asset-reference")
            .map(edge => saved.nodes.find(node => node.id === edge.fromNodeId).metadata.assetId));
        if (acceptance) {
            assert.deepEqual(referenceIds, acceptance.partReferences);
            assert.deepEqual(videos.map(node => Number(node.metadata.seconds)), parts.map(part => part.output));
        } else {
            assert.deepEqual(referenceIds[0], ["image-a", "image-b", assetWrites[0]]);
        }
        if (process.env.STORYBOARD_IMPORT_SNAPSHOT) writeFileSync(process.env.STORYBOARD_IMPORT_SNAPSHOT, JSON.stringify(saved));
        const repeated = await openPreview();
        await submit();
        await repeated.waitFor({ state: "hidden" });
        assert.deepEqual([createWrites.length, uploadWrites.length, assetWrites.length, documents.size], [1, expectedUploads, expectedUploads, 2]);
        assert.deepEqual(unexpectedWrites, []);
    } catch (error) {
        if (process.env.STORYBOARD_IMPORT_SCREENSHOT) await page.screenshot({ path: process.env.STORYBOARD_IMPORT_SCREENSHOT.replace(/\.png$/, "-failure.png") });
        const alerts = await page.frameLocator('iframe[title="团队画布"]').getByRole("dialog", { name: "导入分镜表" }).getByRole("alert").allInnerTexts();
        if (alerts.length) throw new Error(alerts.join("\n"), { cause: error });
        throw error;
    } finally {
        await browser.close();
    }
});
