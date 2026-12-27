import { expect, test } from "bun:test";
import { unusedFFmpegAssetUrls } from "./helpers/unused-ffmpeg-asset-urls";

test("工作流丢失首次响应后重开确认原单，暂停、继续、失败确认与恢复只发一次", async () => {
    const build = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/canvas-workflow-dag-harness.tsx"],
        target:"browser", format:"esm", define:{
            "import.meta.env.DEV":"false", "import.meta.env.PROD":"true", "import.meta.env.MODE":'"production"',
            "import.meta.env.VITE_CANVAS_LOCAL_MODE":'"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL":'"/api"', "process.env.NODE_ENV":'"production"',
        },
        plugins: [unusedFFmpegAssetUrls, { name:"alias", setup(b){
            b.onResolve({ filter: /^@\// }, ({ path }) => ({ path: Bun.resolveSync("../src/" + path.slice(2), import.meta.dir) }));
        } }],
    });
    if (!build.success) throw new Error(build.logs.join("\n"));
    const script = await build.outputs.find(output => output.path.endsWith(".js"))!.arrayBuffer();
    // Let Node own the Playwright pipe on Windows. All HTTP requests are fulfilled in memory.
    const child = Bun.spawn(["node", import.meta.dir + "/fixtures/canvas-workflow-dag-driver.mjs"], {
        stdin: new Uint8Array(script), stdout: "pipe", stderr: "pipe",
    });
    const [output, errors, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    if (code !== 0) throw new Error(output + errors);
    expect(code).toBe(0);
}, 60_000);
