import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer as createNetServer } from "node:net";
import { join, resolve } from "node:path";
import react from "@vitejs/plugin-react";
import { createServer } from "vite";

test("团队表情编辑确认、合成和积分结算", async () => {
    const root = process.env.BEEFTV_ISOLATED_TEST_ROOT || resolve(import.meta.dir, "../../..", ".beeftv-isolated-tests");
    const directory = await mkdtemp(join(root, "emotion-browser-"));
    const webRoot = resolve(import.meta.dir, "..");
    const probe = createNetServer();
    await new Promise<void>((resolve, reject) => { probe.once("error", reject); probe.listen(0, "127.0.0.1", resolve); });
    const address = probe.address();
    if (!address || typeof address === "string") throw new Error("无法选择隔离前端端口");
    const port = address.port;
    await new Promise<void>((resolve, reject) => probe.close(error => error ? reject(error) : resolve()));
    const vite = await createServer({
        configFile: false, envFile: false, envPrefix: "TEAM_EMOTION_FIXTURE_", root: webRoot, publicDir: resolve(webRoot, "public"), cacheDir: join(directory, "vite-cache"),
        plugins: [react()], resolve: { alias: { "@": resolve(webRoot, "src") } },
        define: { __APP_VERSION__: '"fixture"', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
        server: { host: "127.0.0.1", port, strictPort: true, hmr: false }, logLevel: "error",
    });
    try {
        await vite.listen();
        const bound = vite.httpServer?.address();
        if (!bound || typeof bound === "string") throw new Error("隔离前端服务未监听回环地址");
        const child = Bun.spawn(["go", "test", "./internal/bootstrap", "-run", "^TestTeamEmotionBrowser$", "-count=1", "-v"], {
            cwd: resolve(import.meta.dir, "../../backend"),
            env: { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", USERPROFILE: process.env.USERPROFILE || "", LOCALAPPDATA: process.env.LOCALAPPDATA || "", APPDATA: process.env.APPDATA || "", TEMP: directory, TMP: directory, TMPDIR: directory, GOTMPDIR: directory, GOCACHE: process.env.GOCACHE || join(directory, "go-cache"), GOMODCACHE: process.env.GOMODCACHE || "", GOENV: "off", TEAM_EMOTION_PHYSICAL_TMP: directory, TEAM_EMOTION_UI_VITE: `http://127.0.0.1:${bound.port}`, GIN_MODE: "release", GOPROXY: "off", GOSUMDB: "off", GOTOOLCHAIN: "local" },
            stdout: "pipe", stderr: "pipe",
        });
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (code !== 0) throw new Error(`表情编辑浏览器测试失败：\n${stdout}\n${stderr}`);
        expect(stdout).toContain("PASS: TestTeamEmotionBrowser");
    } finally {
        await vite.close();
        await rm(directory, { recursive: true, force: true });
    }
}, 300_000);
