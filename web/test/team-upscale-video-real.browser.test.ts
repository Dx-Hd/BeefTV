import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import react from "@vitejs/plugin-react";
import { createServer } from "vite";

test.skipIf(!process.env.BEEFTV_ISOLATED_TEST_ROOT || !process.env.BEEFTV_IMPORT_SYNTHETIC_FFMPEG || !process.env.BEEFTV_IMPORT_SYNTHETIC_FFPROBE)("团队视频超分确认、结算与画布回写", async () => {
    const tempRoot = process.env.BEEFTV_ISOLATED_TEST_ROOT;
    const ffmpeg = process.env.BEEFTV_IMPORT_SYNTHETIC_FFMPEG;
    const ffprobe = process.env.BEEFTV_IMPORT_SYNTHETIC_FFPROBE;
    if (!tempRoot || !ffmpeg || !ffprobe) throw new Error("需要配置隔离测试目录和合成媒体工具");
    const directory = await mkdtemp(join(tempRoot, "team-video-upscale-"));
    const webRoot = resolve(import.meta.dir, "..");
    const vite = await createServer({
        configFile: false, envFile: false, envPrefix: "TEAM_VIDEO_UPSCALE_FIXTURE_", root: webRoot, publicDir: false, cacheDir: join(directory, "vite-cache"),
        plugins: [react()], resolve: { alias: { "@": resolve(webRoot, "src") } },
        define: { __APP_VERSION__: '"fixture"', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
        server: { host: "127.0.0.1", port: 0, hmr: false }, logLevel: "error",
    });
    try {
        await vite.listen();
        const address = vite.httpServer?.address();
        if (!address || typeof address === "string") throw new Error("隔离前端服务未监听回环地址");
        const child = Bun.spawn(["go", "test", "./internal/bootstrap", "-run", "^TestTeamUpscaleProductionRoutesAndWorker/video-completed$", "-count=1", "-timeout=5m", "-v"], {
            cwd: resolve(import.meta.dir, "../../backend"),
            env: {
                PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", USERPROFILE: process.env.USERPROFILE || "", LOCALAPPDATA: process.env.LOCALAPPDATA || "", APPDATA: process.env.APPDATA || "",
                TEMP: directory, TMP: directory, TMPDIR: directory, GOTMPDIR: directory, GOCACHE: process.env.GOCACHE || join(directory, "go-cache"), GOMODCACHE: process.env.GOMODCACHE || "",
                TEAM_UPSCALE_VIDEO_UI_VITE: `http://127.0.0.1:${address.port}`, BEEFTV_IMPORT_SYNTHETIC_FFMPEG: ffmpeg, BEEFTV_IMPORT_SYNTHETIC_FFPROBE: ffprobe,
                GIN_MODE: "release", GOENV: "off", GOPROXY: "off", GOSUMDB: "off", GOTOOLCHAIN: "local",
            },
            stdout: "pipe", stderr: "pipe",
        });
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (code !== 0) throw new Error(`团队视频超分浏览器测试失败：\n${stdout}\n${stderr}`);
        expect(stdout).toContain("PASS: TestTeamUpscaleProductionRoutesAndWorker/video-completed");
    } finally {
        await vite.close();
        await rm(directory, { recursive: true, force: true });
    }
}, 360_000);
