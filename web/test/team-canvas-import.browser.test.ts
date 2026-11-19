import { expect, test } from "bun:test";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

test("隔离浏览器导入团队画布并在回执丢失后核对原操作", async () => {
    const build = await Bun.build({
        entrypoints: [join(import.meta.dir, "fixtures/team-canvas-import-browser-harness.ts")],
        target: "browser", format: "esm",
        define: {
            "import.meta.env.DEV": "false", "import.meta.env.PROD": "true", "import.meta.env.MODE": '"production"',
            "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"',
            "process.env.NODE_ENV": '"production"',
        },
        plugins: [{ name: "alias", setup(builder) {
            builder.onResolve({ filter: /^@\// }, (args) => ({ path: Bun.resolveSync("../src/" + args.path.slice(2), import.meta.dir) }));
            builder.onResolve({ filter: /^@ffmpeg\/core(?:\/wasm)?\?url$/ }, (args) => ({ path: args.path, namespace: "unused-ffmpeg" }));
            builder.onLoad({ filter: /.*/, namespace: "unused-ffmpeg" }, () => ({ contents: 'export default "";', loader: "js" }));
        } }],
    });
    if (!build.success) throw new Error(build.logs.join("\n"));
    const directory = await mkdtemp(join(tmpdir(), "beeftv-team-import-test-"));
    try {
        const bundle = join(directory, "fixture.js");
        await writeFile(bundle, await build.outputs.find((output) => output.path.endsWith(".js"))!.text());
        const child = Bun.spawn(["go", "test", "./internal/handler", "-run", "^TestTeamCanvasImportBrowser$", "-count=1", "-v"], {
            cwd: resolve(import.meta.dir, "../../backend"),
            env: { ...process.env, TEAM_CANVAS_IMPORT_BROWSER_BUNDLE: bundle, GOPROXY: "off", GOSUMDB: "off", GOTOOLCHAIN: "local" },
            stdout: "pipe", stderr: "pipe",
        });
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (code !== 0) throw new Error(`隔离浏览器导入失败：\n${stdout}\n${stderr}`);
        expect(stdout).toContain("PASS: TestTeamCanvasImportBrowser");
    } finally {
        await rm(directory, { recursive: true, force: true });
    }
}, 120_000);
