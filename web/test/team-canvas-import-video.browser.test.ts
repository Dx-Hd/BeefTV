import { expect, test } from "bun:test";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, isAbsolute, join, relative, resolve } from "node:path";
import { build } from "vite";

async function runArchiveBrowser(groupsOnly: boolean) {
    const parent = await realpath(tmpdir());
    const prefix = "beeftv-video-import-browser-";
    const dir = await mkdtemp(join(tmpdir(), prefix));
    const original = await realpath(dir);
    const environment: Record<string, string> = {};
    for (const name of ["PATH", "Path", "SystemRoot", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "HOMEDRIVE", "HOMEPATH", "ProgramFiles", "ProgramFiles(x86)", "GOCACHE", "GOMODCACHE", "BEEFTV_IMPORT_SYNTHETIC_FFMPEG", "BEEFTV_IMPORT_SYNTHETIC_FFPROBE"]) {
        if (process.env[name] !== undefined) environment[name] = process.env[name]!;
    }
    Object.assign(environment, { TEMP: dir, TMP: dir, TMPDIR: dir, GOTMPDIR: dir, GOENV: "off", GOPROXY: "off", GOSUMDB: "off", GOTOOLCHAIN: "local" });
    try {
        const dist = join(dir, "dist");
        await build({ configFile: false, envFile: false, envPrefix: "SYNTHETIC_FIXTURE_", cacheDir: join(dir, "vite-cache"), root: resolve(import.meta.dir, ".."), publicDir: false, logLevel: "error",
            define: { __APP_VERSION__: '"test"', __APP_CHANGELOG__: '""', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
            resolve: { alias: { "@": resolve(import.meta.dir, "../src") } },
            build: { outDir: dist, emptyOutDir: true, rolldownOptions: { input: resolve(import.meta.dir, "fixtures/team-canvas-import-video-browser-harness.html") } },
        });
        const goTest = groupsOnly ? "TestTeamCanvasImportGroupsBrowser" : "TestTeamCanvasImportVideoBrowser";
        const child = Bun.spawn(["go", "test", "./internal/handler", "-run", `^${goTest}$`, "-count=1", "-v"], {
            cwd: resolve(import.meta.dir, "../../backend"), env: { ...environment, TEAM_CANVAS_IMPORT_VIDEO_DIST: dist }, stdout: "pipe", stderr: "pipe",
        });
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (code !== 0) throw new Error(`归档浏览器测试失败：\n${stdout}\n${stderr}`);
        expect(stdout).toContain(`PASS: ${goTest}`);
    } finally {
        const actual = await realpath(dir);
        const child = relative(parent, actual);
        if (actual !== original || !child || isAbsolute(child) || dirname(child) !== "." || !basename(child).startsWith(prefix)) throw new Error("隔离测试目录已变化，未清理");
        await rm(dir, { recursive: true, force: true });
    }
}

test.skipIf(!process.env.BEEFTV_IMPORT_SYNTHETIC_FFMPEG || !process.env.BEEFTV_IMPORT_SYNTHETIC_FFPROBE)("真实视频节点播放个人归档，回执丢失后恢复原操作", () => runArchiveBrowser(false), 180_000);
test("个人归档导入团队后保留嵌套分组及画布交互", () => runArchiveBrowser(true), 180_000);
