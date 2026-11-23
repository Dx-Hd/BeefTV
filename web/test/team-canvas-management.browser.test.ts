import { beforeAll, expect, test } from "bun:test";
import { unusedFFmpegAssetUrls } from "./helpers/unused-ffmpeg-asset-urls";

let script = "";

beforeAll(async () => {
    const build = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/team-canvas-management-harness.tsx"],
        target: "browser", format: "esm",
        define: {
            "import.meta.env.DEV": "false", "import.meta.env.PROD": "true", "import.meta.env.MODE": '"production"',
            "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"',
            "process.env.NODE_ENV": '"production"',
        },
        plugins: [unusedFFmpegAssetUrls, { name: "alias", setup(builder) {
            builder.onResolve({ filter: /^@\// }, (args) => ({ path: Bun.resolveSync("../src/" + args.path.slice(2), import.meta.dir) }));
        } }],
    });
    if (!build.success) throw new Error(build.logs.join("\n"));
    script = await build.outputs.find((output) => output.path.endsWith(".js"))!.text();
}, 60_000);

async function runBrowserFixture(scenario: string) {
    const child = Bun.spawn(["node", import.meta.dir + "/fixtures/team-canvas-management-browser-driver.mjs", scenario], {
        stdin: new Blob([script]), stdout: "pipe", stderr: "pipe",
    });
    const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    if (code !== 0) throw new Error(`隔离浏览器测试失败：${stdout}\n${stderr}`);
    return stdout;
}

test("团队画布 hook 列出画布、复制并向宿主发送切换消息", async () => {
    expect(await runBrowserFixture("editor")).toContain("fixture passed");
}, 60_000);

test("未保存编辑阻断切换，查看成员只能读取和切换", async () => {
    expect(await runBrowserFixture("viewer-and-draft")).toContain("fixture passed");
}, 60_000);
