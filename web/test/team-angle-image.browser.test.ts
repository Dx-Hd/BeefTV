import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer as createNetServer } from "node:net";
import { join, resolve } from "node:path";
import react from "@vitejs/plugin-react";
import { createServer } from "vite";

test("团队图片编辑保留原图、蒙版和批量数量并防止重复操作", async () => {
    const directory = await mkdtemp(join(resolve(import.meta.dir, "../../..", ".beeftv-isolated-tests"), "team-angle-"));
    const webRoot = resolve(import.meta.dir, "..");
    const probe = createNetServer();
    await new Promise<void>((resolve, reject) => { probe.once("error", reject); probe.listen(0, "127.0.0.1", resolve); });
    const address = probe.address();
    if (!address || typeof address === "string") throw new Error("无法选择隔离前端端口");
    const port = address.port;
    await new Promise<void>((resolve, reject) => probe.close(error => error ? reject(error) : resolve()));
    const vite = await createServer({ configFile: false, envFile: false, root: webRoot, publicDir: false, cacheDir: join(directory, "vite"), plugins: [react()], resolve: { alias: { "@": resolve(webRoot, "src") } }, define: { __APP_VERSION__: '"fixture"', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' }, server: { host: "127.0.0.1", port, strictPort: true, hmr: false }, logLevel: "error" });
    try {
        await vite.listen();
        const address = vite.httpServer?.address();
        if (!address || typeof address === "string") throw new Error("隔离前端服务未监听回环地址");
        const child = Bun.spawn(["node", "test/fixtures/team-angle-image-browser-driver.mjs"], {
            cwd: webRoot,
            env: { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", USERPROFILE: process.env.USERPROFILE || "", LOCALAPPDATA: process.env.LOCALAPPDATA || "", APPDATA: process.env.APPDATA || "", TEMP: directory, TMP: directory, TMPDIR: directory, TEAM_ANGLE_FIXTURE_URL: `http://127.0.0.1:${address.port}` },
            stdout: "pipe", stderr: "pipe",
        });
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (code !== 0) throw new Error(`团队多角度浏览器测试失败：\n${stdout}\n${stderr}`);
        expect(stdout).toContain("team angle handoff passed");
    } finally {
        await vite.close();
        await rm(directory, { recursive: true, force: true });
    }
}, 120_000);
