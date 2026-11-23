import { beforeAll, expect, test } from "bun:test";

let script = "";

beforeAll(async () => {
    const build = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/team-canvas-export-browser-harness.ts"],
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
    script = await build.outputs.find((output) => output.path.endsWith(".js"))!.text();
}, 60_000);

test("团队 iframe 导出绘图并通过原 v4 导入器恢复，中断和读取失败不保存", async () => {
    const child = Bun.spawn(["node", import.meta.dir + "/fixtures/team-canvas-export-browser-driver.mjs"], {
        stdin: new Blob([script]), stdout: "pipe", stderr: "pipe",
    });
    const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    if (code !== 0) throw new Error(`隔离浏览器测试失败：${stdout}\n${stderr}`);
    expect(stdout).toContain("fixture passed: drawing restore concurrency all current editor viewer cancel switch missing");
}, 90_000);
