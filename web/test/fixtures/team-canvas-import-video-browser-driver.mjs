import assert from "node:assert/strict";
import { strFromU8, strToU8, unzipSync, zipSync } from "fflate";
import { chromium } from "playwright";

const origin = process.argv[2];
const groupsOnly = process.env.TEAM_CANVAS_GROUPS_ONLY === "1";
const browser = await chromium.launch({ headless: true });
try {
    for (const format of groupsOnly ? [] : ["mp4", "webm"]) {
        const context = await browser.newContext({ serviceWorkers: "block" });
        const page = await context.newPage();
        const errors = [];
        let interrupted = false;
        page.on("pageerror", (error) => errors.push(error.message));
        await page.route("**/*", async (route) => {
            const request = route.request();
            const url = new URL(request.url());
            if (url.origin !== origin || (url.pathname.startsWith("/api/") && !url.pathname.startsWith("/api/team/"))) {
                errors.push(`unexpected request: ${url.origin}${url.pathname}`);
                await route.abort();
                return;
            }
            if (request.method() === "POST" && url.pathname.startsWith("/api/team/canvas-imports/") && !interrupted) {
                interrupted = true;
                const response = await route.fetch();
                assert.equal(response.status(), 200);
                await route.abort("connectionreset");
                return;
            }
            await route.continue();
        });
        await page.goto(`${origin}/fixture?format=${format}`);
        await page.locator("#status").getByText("ready").waitFor();
        await page.getByRole("button", { name: "导入", exact: true }).click();
        await page.locator("#status").getByText(/^error:/).waitFor({ timeout: 30000 });
        assert.equal(interrupted, true);
        await page.getByRole("button", { name: "核对" }).click();
        await page.locator("#status").getByText("committed").waitFor();
        const result = await page.evaluate(() => window.importResult);
        assert.equal(result.projectIds.length, 1);
        assert.equal(result.assetIds.length, 1);
        assert.equal(result.resourceIds.length, 1);
        const node = await page.evaluate(() => window.renderImportedVideo());
        assert.equal(node.metadata.storageKey, `resource:${result.resourceIds[0]}`);
        assert.equal(node.metadata.content, `/api/team/resources/${result.resourceIds[0]}/file`);
        assert.equal(node.metadata.hasAudio, true);
        await page.waitForFunction(() => { const video = document.querySelector("video"); return video && video.readyState >= 2 && video.videoWidth === 64 && video.videoHeight === 64; }, undefined, { timeout: 30000 });
        const personalArchive = unzipSync(new Uint8Array(await (await page.request.get(`${origin}/fixture.zip?format=${format}`)).body()));
        const originalBytes = Buffer.from(personalArchive["projects/video.bin"]);
        const [download] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name: "导出团队媒体", exact: true }).click()]);
        const chunks = [];
        for await (const chunk of await download.createReadStream()) chunks.push(chunk);
        const teamBytes = Buffer.concat(chunks);
        const teamArchive = unzipSync(teamBytes);
        const teamProject = JSON.parse(strFromU8(teamArchive["projects.json"])).projects[0];
        const teamVideoAssets = JSON.parse(strFromU8(teamArchive["team-assets.json"])).assets;
        assert.equal(teamProject.files.length, 1);
        assert.deepEqual(Buffer.from(teamArchive[teamProject.files[0].path]), originalBytes);
        assert.equal(teamVideoAssets.length, 1);
        assert.equal(teamVideoAssets[0].document.id, result.assetIds[0]);
        assert.equal(teamVideoAssets[0].document.kind, "video");
        assert.equal(teamVideoAssets[0].document.data.hasAudio, true);
        assert.deepEqual(Buffer.from(teamArchive[teamVideoAssets[0].files[0].path]), originalBytes);
        await page.evaluate((bytes) => window.selectPersonalArchive(bytes), [...teamBytes]);
        await page.getByRole("button", { name: "导入", exact: true }).click();
        await page.locator("#status").getByText("committed").waitFor({ timeout: 30000 });
        const restored = await page.evaluate(() => window.importResult);
        assert.notEqual(restored.projectIds[0], result.projectIds[0]);
        assert.notEqual(restored.assetIds[0], result.assetIds[0]);
        assert.notEqual(restored.resourceIds[0], result.resourceIds[0]);
        const restoredNode = await page.evaluate(() => window.renderImportedVideo());
        assert.equal(restoredNode.metadata.storageKey, `resource:${restored.resourceIds[0]}`);
        assert.equal(restoredNode.metadata.assetId, restored.assetIds[0]);
        assert.equal(restoredNode.metadata.hasAudio, true);
        const restoredBytes = await page.evaluate(async (id) => [...new Uint8Array(await (await fetch(`/api/team/resources/${encodeURIComponent(id)}/file`)).arrayBuffer())], restored.resourceIds[0]);
        assert.deepEqual(Buffer.from(restoredBytes), originalBytes);
        await page.waitForFunction(() => { const video = document.querySelector("video"); return video && video.readyState >= 2 && video.videoWidth === 64 && video.videoHeight === 64; }, undefined, { timeout: 30000 });
        const audioTracks = await page.evaluate(async () => {
            const video = document.querySelector("video");
            await video.play();
            const stream = video.captureStream();
            await new Promise((resolve) => setTimeout(resolve, 100));
            const count = stream.getAudioTracks().filter((track) => track.readyState === "live").length;
            stream.getTracks().forEach((track) => track.stop());
            return count;
        });
        assert.equal(audioTracks, 1);
        const damagedArchive = unzipSync(new Uint8Array(await (await page.request.get(`${origin}/fixture.zip?format=${format}`)).body()));
        damagedArchive["projects/video.bin"] = damagedArchive["projects/video.bin"].subarray(0, originalBytes.length - 100);
        const damagedManifest = JSON.parse(strFromU8(damagedArchive["projects.json"]));
        damagedManifest.projects[0].files[0].bytes = damagedArchive["projects/video.bin"].length;
        damagedArchive["projects.json"] = strToU8(JSON.stringify(damagedManifest));
        await page.evaluate((bytes) => window.selectPersonalArchive(bytes), [...zipSync(damagedArchive)]);
        const rejected = page.waitForResponse((response) => response.request().method() === "POST" && response.url().includes("/api/team/canvas-imports/"));
        await page.getByRole("button", { name: "导入", exact: true }).click();
        const rejectedResponse = await rejected;
        assert(rejectedResponse.status() >= 400 && rejectedResponse.status() < 500);
        await page.locator("#status").getByText(/^error:/).waitFor();
        assert.deepEqual(errors, []);
        await context.close();
    }
    {
        const context = await browser.newContext({ serviceWorkers: "block" });
        const page = await context.newPage();
        const errors = [];
        page.on("pageerror", (error) => errors.push(error.message));
        await page.route("**/*", async (route) => {
            const url = new URL(route.request().url());
            if (url.origin !== origin || (url.pathname.startsWith("/api/") && !url.pathname.startsWith("/api/team/"))) {
                errors.push(`unexpected request: ${url.origin}${url.pathname}`);
                return route.abort();
            }
            await route.continue();
        });
        await page.goto(`${origin}/fixture?format=groups`);
        await page.locator("#status").getByText("ready").waitFor();
        const readDownload = async (name) => {
            const [download] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name, exact: true }).click()]);
            const chunks = [];
            for await (const chunk of await download.createReadStream()) chunks.push(chunk);
            return Buffer.concat(chunks);
        };
        const exported = await readDownload("导出个人");
        const source = JSON.parse(strFromU8(unzipSync(exported)["projects.json"])).projects[0].project;
        await page.evaluate((bytes) => window.selectPersonalArchive(bytes), [...exported]);
        await page.getByRole("button", { name: "导入", exact: true }).click();
        await page.locator("#status").getByText("committed").waitFor({ timeout: 30000 });
        const result = await page.evaluate(() => window.importResult);
        await page.getByRole("button", { name: "核对" }).click();
        await page.locator("#status").getByText("committed").waitFor();
        assert.deepEqual(await page.evaluate(() => window.importResult), result);
        const nodes = await page.evaluate(() => window.renderImportedGroups());
        await page.locator('[data-node-id="text"]').waitFor();
        for (const [id, parent] of [["group", "outer"], ["text", "group"]]) {
            const item = page.locator(`[data-node-id="${id}"]`);
            assert.equal(await item.getAttribute("data-canvas-parent-id"), parent);
        }
        for (const node of nodes) {
            const transform = await page.locator(`[data-node-id="${node.id}"]`).evaluate((element) => element.style.transform);
            assert.equal(transform, `translate(${node.position.x}px, ${node.position.y}px)`);
        }
        const restoredArchive = await readDownload("导出导入结果");
        const restored = JSON.parse(strFromU8(unzipSync(restoredArchive)["projects.json"])).projects[0].project;
        for (const original of source.nodes) {
            const node = restored.nodes.find((item) => item.id === original.id);
            assert(node);
            assert.equal(node.parentId, original.parentId);
            assert.deepEqual(node.position, original.position);
        }
        await page.evaluate(() => window.mountNestedInteraction());
        await page.waitForFunction(() => typeof window.nestedState === "function");
        const outer = page.locator('[data-node-id="outer"]');
        await outer.getByRole("button", { name: "折叠背板" }).click();
        await page.waitForFunction(() => !window.nestedState().visible.includes("text"));
        let state = await page.evaluate(() => window.nestedState());
        assert(!state.visible.includes("group"));
        assert.deepEqual(state.connections, [{ from: "outer", to: "external" }]);
        await outer.getByRole("button", { name: "展开背板" }).click();
        const inner = page.locator('[data-node-id="group"]');
        await inner.getByRole("button", { name: "折叠背板" }).click();
        await page.waitForFunction(() => !window.nestedState().visible.includes("text"));
        state = await page.evaluate(() => window.nestedState());
        assert(state.visible.includes("group"));
        assert.deepEqual(state.connections, [{ from: "group", to: "external" }]);
        await inner.getByRole("button", { name: "展开背板" }).click();
        await page.waitForFunction(() => window.nestedState().visible.includes("text"));
        const before = await page.evaluate(() => window.nestedState().nodes);
        const frameHeader = outer.locator("[data-canvas-frame-header]");
        await frameHeader.scrollIntoViewIfNeeded();
        const header = await frameHeader.boundingBox();
        assert(header);
        await page.mouse.move(header.x + header.width - 20, header.y + header.height / 2);
        await page.mouse.down();
        const dragStart = await page.evaluate(({ x, y }) => ({ state: window.nestedState(), target: document.elementFromPoint(x, y)?.outerHTML.slice(0, 500) }), { x: header.x + header.width - 20, y: header.y + header.height / 2 });
        assert(dragStart.state.dragging, `drag did not start: ${JSON.stringify(dragStart)}`);
        await page.mouse.move(header.x + header.width + 30, header.y + header.height / 2 + 40, { steps: 5 });
        await page.mouse.up();
        await page.waitForFunction((oldX) => window.nestedState().nodes.find((node) => node.id === "outer").position.x !== oldX, before.find((node) => node.id === "outer").position.x);
        state = await page.evaluate(() => window.nestedState());
        const oldById = new Map(before.map((node) => [node.id, node]));
        const newById = new Map(state.nodes.map((node) => [node.id, node]));
        const dx = newById.get("outer").position.x - oldById.get("outer").position.x;
        const dy = newById.get("outer").position.y - oldById.get("outer").position.y;
        for (const id of ["group", "text"]) {
            assert.equal(newById.get(id).position.x - oldById.get(id).position.x, dx);
            assert.equal(newById.get(id).position.y - oldById.get(id).position.y, dy);
            assert.equal(newById.get(id).parentId, oldById.get(id).parentId);
        }
        const dragText = async (offsetX, offsetY, parentId) => {
            const textNode = page.locator('[data-node-id="text"]');
            await textNode.scrollIntoViewIfNeeded();
            const textBox = await textNode.boundingBox();
            assert(textBox);
            const x = textBox.x + textBox.width / 2;
            const y = textBox.y + 20;
            await page.mouse.move(x, y);
            await page.mouse.down();
            const start = await page.evaluate(({ x, y }) => ({ x, y, viewport: [innerWidth, innerHeight], scroll: [scrollX, scrollY], state: window.nestedState(), target: document.elementFromPoint(x, y)?.outerHTML.slice(0, 500) }), { x, y });
            assert(start.state.dragging, `text drag did not start: ${JSON.stringify(start)}`);
            await page.mouse.move(x + offsetX, y + offsetY, { steps: 5 });
            await page.mouse.up();
            await page.waitForFunction((expected) => window.nestedState().nodes.find((node) => node.id === "text").parentId === expected, parentId);
        };
        await dragText(300, 200, "outer");
        await dragText(-300, -200, "group");
        await page.evaluate(() => window.duplicateNested());
        await page.waitForFunction(() => window.nestedState().nodes.length === 7);
        state = await page.evaluate(() => window.nestedState());
        const copies = state.nodes.filter((node) => !newById.has(node.id));
        const copiedOuter = copies.find((node) => !node.parentId);
        const copiedInner = copies.find((node) => node.parentId === copiedOuter.id);
        const copiedText = copies.find((node) => node.parentId === copiedInner.id);
        assert(copiedText);
        await outer.getByRole("button", { name: "折叠背板" }).click();
        await page.waitForFunction(() => !window.nestedState().visible.includes("text"));
        const beforeSave = await page.evaluate(() => window.nestedState());
        const saved = await page.evaluate(() => window.saveNestedInteraction());
        assert(saved.revision > saved.previousRevision);
        await page.reload();
        await page.locator("#status").getByText("ready").waitFor();
        const reopened = await page.evaluate((id) => window.reopenNestedInteraction(id), saved.id);
        assert.equal(reopened.revision, saved.revision);
        await page.waitForFunction(() => typeof window.nestedState === "function" && !window.nestedState().visible.includes("text"));
        const restoredState = await page.evaluate(() => window.nestedState());
        assert.equal(restoredState.nodes.length, beforeSave.nodes.length);
        for (const beforeNode of beforeSave.nodes) {
            const afterNode = restoredState.nodes.find((node) => node.id === beforeNode.id);
            assert(afterNode);
            assert.equal(afterNode.parentId, beforeNode.parentId);
            assert.deepEqual(afterNode.position, beforeNode.position);
            assert.equal(Boolean(afterNode.metadata?.frame?.collapsed), Boolean(beforeNode.metadata?.frame?.collapsed));
        }
        assert.deepEqual(restoredState.rawConnections, beforeSave.rawConnections);
        assert.deepEqual(restoredState.connections, [{ from: "outer", to: "external" }]);
        await page.locator('[data-node-id="outer"]').getByRole("button", { name: "展开背板" }).click();
        await page.waitForFunction(() => window.nestedState().visible.includes("text"));
        assert.deepEqual(errors, []);
        await context.close();
    }
    if (!groupsOnly) {
        const context = await browser.newContext({ serviceWorkers: "block" });
        const page = await context.newPage();
        const errors = [];
        page.on("pageerror", (error) => errors.push(error.message));
        await page.route("**/*", async (route) => {
            const url = new URL(route.request().url());
            if (url.origin !== origin || (url.pathname.startsWith("/api/") && !url.pathname.startsWith("/api/team/"))) {
                errors.push(`unexpected request: ${url.origin}${url.pathname}`);
                return route.abort();
            }
            await route.continue();
        });
        await page.goto(`${origin}/fixture?format=personal-media`);
        await page.locator("#status").getByText("ready").waitFor();
        await page.evaluate(() => window.preparePersonalMedia());
        const downloadBytes = async (name) => {
            const [download] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name, exact: true }).click()]);
            const chunks = [];
            for await (const chunk of await download.createReadStream()) chunks.push(chunk);
            return Buffer.concat(chunks);
        };
        const original = await downloadBytes("导出个人媒体");
        const originalArchive = unzipSync(original);
        const originalEntry = JSON.parse(strFromU8(originalArchive["projects.json"])).projects[0];
        const originalProject = originalEntry.project;
        await page.evaluate((bytes) => window.selectPersonalArchive(bytes), [...original]);
        await page.getByRole("button", { name: "导入", exact: true }).click();
        await page.locator("#status").getByText("committed").waitFor({ timeout: 30000 });
        const result = await page.evaluate(() => window.importResult);
        assert.equal(result.assetIds.length, 3);
        assert.equal(result.resourceIds.length, 3);
        await page.getByRole("button", { name: "核对" }).click();
        await page.locator("#status").getByText("committed").waitFor();
        assert.deepEqual(await page.evaluate(() => window.importResult), result);
        const image = await page.evaluate(() => window.renderImportedMedia("image"));
        await page.waitForFunction(() => { const img = document.querySelector("#canvas-node img"); return img && img.complete && img.naturalWidth === 2; }, undefined, { timeout: 30000 });
        assert(image.metadata.storageKey.startsWith("resource:"));
        const audio = await page.evaluate(() => window.renderImportedMedia("audio"));
        await page.getByRole("button", { name: "播放音频" }).click();
        await page.getByRole("button", { name: "暂停音频" }).waitFor({ timeout: 30000 });
        assert(audio.metadata.storageKey.startsWith("resource:"));
        const nodes = await page.evaluate(() => window.renderImportedGroups());
        for (const node of nodes) {
            const source = originalProject.nodes.find((item) => item.id === node.id);
            assert(source);
            assert.equal(node.parentId, source.parentId);
            assert.deepEqual(node.position, source.position);
        }
        const restored = await downloadBytes("导出导入结果");
        const restoredArchive = unzipSync(restored);
        const restoredProject = JSON.parse(strFromU8(restoredArchive["projects.json"])).projects[0];
        assert.equal(restoredProject.files.length, 3);
        for (const originalNode of originalProject.nodes.filter((node) => ["image", "audio"].includes(node.type))) {
            const restoredNode = restoredProject.project.nodes.find((node) => node.id === originalNode.id);
            const originalFile = originalEntry.files.find((file) => file.storageKey === originalNode.metadata.storageKey);
            const restoredFile = restoredProject.files.find((file) => file.storageKey === restoredNode.metadata.storageKey);
            assert(originalFile && restoredFile);
            assert.equal(restoredFile.mimeType, originalFile.mimeType);
            assert.deepEqual(Buffer.from(restoredArchive[restoredFile.path]), Buffer.from(originalArchive[originalFile.path]));
        }
        const teamArchiveBytes = await downloadBytes("导出团队媒体");
        const teamArchive = unzipSync(teamArchiveBytes);
        const teamEntry = JSON.parse(strFromU8(teamArchive["projects.json"])).projects[0];
        const assets = JSON.parse(strFromU8(teamArchive["team-assets.json"])).assets;
        assert.equal(assets.length, 3);
        for (const originalNode of originalProject.nodes.filter((node) => ["image", "audio"].includes(node.type))) {
            const teamNode = teamEntry.project.nodes.find((node) => node.id === originalNode.id);
            const originalFile = originalEntry.files.find((file) => file.storageKey === originalNode.metadata.storageKey);
            const teamFile = teamEntry.files.find((file) => file.storageKey === teamNode.metadata.storageKey);
            assert(originalFile && teamFile);
            assert.deepEqual(Buffer.from(teamArchive[teamFile.path]), Buffer.from(originalArchive[originalFile.path]));
        }
        await page.evaluate((bytes) => window.selectPersonalArchive(bytes), [...teamArchiveBytes]);
        await page.getByRole("button", { name: "导入", exact: true }).click();
        await page.locator("#status").getByText("committed").waitFor({ timeout: 30000 });
        const teamRestored = await page.evaluate(() => window.importResult);
        assert.equal(teamRestored.assetIds.length, 3);
        assert.equal(teamRestored.resourceIds.length, 3);
        assert.notEqual(teamRestored.projectIds[0], result.projectIds[0]);
        const teamNodes = await page.evaluate(() => window.renderImportedGroups());
        for (const originalNode of originalProject.nodes) {
            const teamNode = teamNodes.find((node) => node.id === originalNode.id);
            assert(teamNode);
            assert.equal(teamNode.parentId, originalNode.parentId);
            assert.deepEqual(teamNode.position, originalNode.position);
            if (!["image", "audio"].includes(originalNode.type)) continue;
            const originalFile = originalEntry.files.find((file) => file.storageKey === originalNode.metadata.storageKey);
            const id = teamNode.metadata.storageKey.slice("resource:".length);
            const actual = await page.evaluate(async (resourceId) => [...new Uint8Array(await (await fetch(`/api/team/resources/${encodeURIComponent(resourceId)}/file`)).arrayBuffer())], id);
            assert.deepEqual(Buffer.from(actual), Buffer.from(originalArchive[originalFile.path]));
        }
        assert.deepEqual(errors, []);
        await context.close();
    }
    process.stdout.write(groupsOnly ? "team groups archive browser passed\n" : "team video archive browser passed\n");
} finally { await browser.close(); }
