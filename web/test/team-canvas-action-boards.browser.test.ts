import { expect, test } from "bun:test";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { createServer as createNetServer } from "node:net";
import { join, resolve } from "node:path";
import react from "@vitejs/plugin-react";
import { createServer } from "vite";

test("团队动作板在临时后端报价、取消、回执丢失恢复并拒绝冲突和查看成员", async () => {
    const build = await Bun.build({
        entrypoints: [join(import.meta.dir, "fixtures/team-action-board-browser-harness.ts")],
        target: "browser", format: "esm",
        define: {
            "import.meta.env.DEV": "false", "import.meta.env.PROD": "true", "import.meta.env.MODE": '"production"',
            "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"',
            "process.env.NODE_ENV": '"production"',
        },
        plugins: [{ name: "alias", setup(builder) {
            builder.onResolve({ filter: /^@\// }, (args) => ({ path: Bun.resolveSync("../src/" + args.path.slice(2), import.meta.dir) }));
            builder.onResolve({ filter: /^@ffmpeg\/core(?:\/wasm)?\?url$/ }, (args) => ({ path: args.path, namespace: "fixture-media" }));
            builder.onLoad({ filter: /.*/, namespace: "fixture-media" }, () => ({ contents: 'export default "";', loader: "js" }));
        } }],
    });
    if (!build.success) throw new Error(build.logs.join("\n"));
    const directory = await mkdtemp(join(tmpdir(), "beeftv-team-action-board-"));
    const webRoot = resolve(import.meta.dir, "..");
    const probe = createNetServer();
    await new Promise<void>((resolve, reject) => { probe.once("error", reject); probe.listen(0, "127.0.0.1", resolve); });
    const probeAddress = probe.address();
    if (!probeAddress || typeof probeAddress === "string") throw new Error("无法选择隔离前端端口");
    const port = probeAddress.port;
    await new Promise<void>((resolve, reject) => probe.close((error) => error ? reject(error) : resolve()));
    const vite = await createServer({
        configFile: false, envFile: false, envPrefix: "ACTION_BOARD_FIXTURE_", root: webRoot, publicDir: false, cacheDir: join(directory, "vite-cache"),
        plugins: [react()], resolve: { alias: { "@": resolve(webRoot, "src") } },
        define: { __APP_VERSION__: '"fixture"', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
        server: { host: "127.0.0.1", port, strictPort: true, hmr: false }, logLevel: "error",
    });
    try {
        await vite.listen();
        const address = vite.httpServer?.address();
        if (!address || typeof address === "string") throw new Error("隔离前端服务未监听回环地址");
        const uiOrigin = `http://127.0.0.1:${address.port}`;
        const bundle = join(directory, "fixture.js");
        await writeFile(bundle, await build.outputs.find((output) => output.path.endsWith(".js"))!.text());
        const child = Bun.spawn(["go", "test", "./internal/handler", "-run", "^TestTeamActionBoardBrowser$", "-count=1", "-v"], {
            cwd: resolve(import.meta.dir, "../../backend"),
            env: { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", USERPROFILE: process.env.USERPROFILE || "", LOCALAPPDATA: process.env.LOCALAPPDATA || "", APPDATA: process.env.APPDATA || "", TEMP: directory, TMP: directory, TEAM_ACTION_BOARD_BROWSER_BUNDLE: bundle, TEAM_ACTION_BOARD_UI_VITE: uiOrigin, GOPROXY: "off", GOSUMDB: "off", GOTOOLCHAIN: "local" },
            stdout: "pipe", stderr: "pipe",
        });
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (code !== 0) throw new Error(`隔离动作板浏览器测试失败：\n${stdout}\n${stderr}`);
        expect(stdout).toContain("PASS: TestTeamActionBoardBrowser");
    } finally {
        await vite.close();
        await rm(directory, { recursive: true, force: true });
    }
}, 300_000);
