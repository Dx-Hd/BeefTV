import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import react from "@vitejs/plugin-react";
import { createServer } from "vite";

test("旧草稿按团队模型固定声音保存", async () => {
    const directory = await mkdtemp(join(resolve(import.meta.dir, "../../..", ".beeftv-isolated-tests"), "legacy-audio-"));
    const webRoot = resolve(import.meta.dir, "..");
    const vite = await createServer({
        configFile: false, envFile: false, root: webRoot, publicDir: false,
        cacheDir: join(directory, "vite-cache"), plugins: [react()],
        resolve: { alias: { "@": resolve(webRoot, "src") } },
        define: { __APP_VERSION__: '"fixture"', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
        server: { host: "127.0.0.1", port: 0, strictPort: true, hmr: false }, logLevel: "error",
    });
    try {
        await vite.listen();
        const address = vite.httpServer?.address();
        if (!address || typeof address === "string") throw new Error("隔离前端服务未监听回环地址");
        const child = Bun.spawn(["node", "--test", "test/team-legacy-recovery.browser.test.mjs"], {
            cwd: webRoot,
            env: { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", USERPROFILE: process.env.USERPROFILE || "", LOCALAPPDATA: process.env.LOCALAPPDATA || "", APPDATA: process.env.APPDATA || "", TEMP: directory, TMP: directory, TMPDIR: directory, TEAM_UNIFIED_FIXTURE_URL: `http://127.0.0.1:${address.port}` },
            stdout: "pipe", stderr: "pipe",
        });
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (code !== 0) throw new Error(`旧草稿浏览器测试失败：\n${stdout}\n${stderr}`);
        expect(stdout).toContain("旧团队草稿先恢复再进入完整画布");
    } finally {
        await vite.close();
        await rm(directory, { recursive: true, force: true });
    }
}, 240_000);
