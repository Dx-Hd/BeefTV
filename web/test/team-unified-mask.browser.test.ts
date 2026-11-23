import { expect, test } from "bun:test";
import { randomUUID } from "node:crypto";
import { mkdtemp, rm, rmdir, symlink } from "node:fs/promises";
import { createServer as createNetServer } from "node:net";
import { join, resolve } from "node:path";
import react from "@vitejs/plugin-react";
import { createServer } from "vite";

test("团队统一画布局部编辑确认与结算", async () => {
    const directory = await mkdtemp(join(resolve(import.meta.dir, "../../..", ".beeftv-isolated-tests"), "unified-mask-"));
    const alias = resolve(import.meta.dir, "../../../..", `unified-mask-temp-${randomUUID()}`);
    const previousTemp = { TEMP: process.env.TEMP, TMP: process.env.TMP, TMPDIR: process.env.TMPDIR };
    let aliasCreated = false;
    try {
        await symlink(directory, alias, "junction");
        aliasCreated = true;
        process.env.TEMP = process.env.TMP = process.env.TMPDIR = alias;
        const webRoot = resolve(import.meta.dir, "..");
        const probe = createNetServer();
        await new Promise<void>((resolve, reject) => { probe.once("error", reject); probe.listen(0, "127.0.0.1", resolve); });
        const address = probe.address();
        if (!address || typeof address === "string") throw new Error("无法选择隔离前端端口");
        const port = address.port;
        await new Promise<void>((resolve, reject) => probe.close(error => error ? reject(error) : resolve()));
        const vite = await createServer({
            configFile: false, envFile: false, envPrefix: "UNIFIED_MASK_FIXTURE_", root: webRoot, publicDir: false, cacheDir: join(alias, "vite-cache"),
            plugins: [react()], resolve: { alias: { "@": resolve(webRoot, "src") } },
            define: { __APP_VERSION__: '"fixture"', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
            server: { host: "127.0.0.1", port, strictPort: true, hmr: false }, logLevel: "error",
        });
        try {
            await vite.listen();
            const bound = vite.httpServer?.address();
            if (!bound || typeof bound === "string") throw new Error("隔离前端服务未监听回环地址");
            const child = Bun.spawn(["go", "test", "./internal/bootstrap", "-run", "^TestTeamUnifiedMaskBrowser$", "-count=1", "-v"], {
                cwd: resolve(import.meta.dir, "../../backend"),
                env: { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", USERPROFILE: process.env.USERPROFILE || "", LOCALAPPDATA: process.env.LOCALAPPDATA || "", APPDATA: process.env.APPDATA || "", TEMP: alias, TMP: alias, TMPDIR: alias, GOCACHE: process.env.UNIFIED_MASK_GO_CACHE || join(alias, "go-cache"), TEAM_UNIFIED_MASK_PHYSICAL_TMP: directory, TEAM_UNIFIED_MASK_UI_VITE: `http://127.0.0.1:${bound.port}`, GIN_MODE: "release", GOPROXY: "off", GOSUMDB: "off", GOTOOLCHAIN: "local" },
                stdout: "pipe", stderr: "pipe",
            });
            const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
            if (code !== 0) throw new Error(`统一画布蒙版浏览器测试失败：\n${stdout}\n${stderr}`);
            expect(stdout).toContain("PASS: TestTeamUnifiedMaskBrowser");
        } finally {
            await vite.close();
        }
    } finally {
        for (const [key, value] of Object.entries(previousTemp)) {
            if (value === undefined) delete process.env[key];
            else process.env[key] = value;
        }
        if (aliasCreated) await rmdir(alias);
        await rm(directory, { recursive: true, force: true });
    }
}, 300_000);
