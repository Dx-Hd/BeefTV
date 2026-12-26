import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer as createNetServer } from "node:net";
import { join, resolve } from "node:path";
import react from "@vitejs/plugin-react";
import { createServer } from "vite";

test("团队分镜和技能授权经过真实画布与隔离后端", async () => {
    const root = resolve(import.meta.dir, "..");
    const probe = createNetServer();
    await new Promise<void>((resolve, reject) => { probe.once("error", reject); probe.listen(0, "127.0.0.1", resolve); });
    const reservation = probe.address();
    await new Promise<void>((resolve, reject) => probe.close(error => error ? reject(error) : resolve()));
    if (!reservation || typeof reservation === "string") throw new Error("无法选择隔离前端端口");
    const directory = await mkdtemp(join(process.env.STORYBOARD_FIXTURE_TEMP || process.env.BEEFTV_ISOLATED_TEST_ROOT || resolve(import.meta.dir, "../../..", ".beeftv-isolated-tests"), "storyboard-"));
    const vite = await createServer({
        configFile: false, envFile: false, root, publicDir: false, cacheDir: join(directory, "vite-cache"),
        plugins: [react()], resolve: { alias: { "@": resolve(root, "src") } },
        define: { __APP_VERSION__: '"fixture"', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
        server: { host: "127.0.0.1", port: reservation.port, strictPort: true, hmr: false }, logLevel: "error",
    });
    try {
        await vite.listen();
        const address = vite.httpServer?.address();
        if (!address || typeof address === "string") throw new Error("隔离前端服务未监听回环地址");
        const child = Bun.spawn(["go", "test", "-mod=readonly", "./internal/handler", "-run", "^(TestTeamCanvasStoryboardBrowserWithSyntheticDatabase|TestTeamStoryboardSkillsBrowserWithSyntheticDatabase)$", "-count=1", "-v", "-timeout=6m"], {
            cwd: resolve(root, "../backend"),
            env: {
                PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", USERPROFILE: process.env.USERPROFILE || "", LOCALAPPDATA: process.env.LOCALAPPDATA || "", APPDATA: process.env.APPDATA || "",
                TEMP: directory, TMP: directory, TMPDIR: directory, GOTMPDIR: directory, GOCACHE: process.env.STORYBOARD_FIXTURE_GO_CACHE || process.env.GOCACHE || join(directory, "go-cache"),
                // Go 公开技能和本团队私有技能按团队共享。Rust 的逐成员授权单独使用真实成员回执验证。
                STORYBOARD_SYNTHETIC_SKILL_MODE: "shared",
                GOENV: "off", GOTOOLCHAIN: "local", GOPROXY: "off", GOSUMDB: "off", TEAM_UNIFIED_FIXTURE_URL: `http://127.0.0.1:${address.port}`,
            },
            stdout: "pipe", stderr: "pipe",
        });
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (code !== 0) throw new Error(`分镜浏览器验收失败：\n${stdout}\n${stderr}`);
        expect(stdout).toContain("PASS: TestTeamCanvasStoryboardBrowserWithSyntheticDatabase");
        expect(stdout).toContain("PASS: TestTeamStoryboardSkillsBrowserWithSyntheticDatabase");
    } finally {
        await vite.close();
        await rm(directory, { recursive: true, force: true });
    }
}, 420_000);
