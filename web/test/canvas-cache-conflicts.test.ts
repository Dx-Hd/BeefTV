import { expect, test } from "bun:test";
import { unusedFFmpegAssetUrls } from "./helpers/unused-ffmpeg-asset-urls";

test("多标签离线编辑、删除和提交日记共用真实 IndexedDB 时不丢稿", async () => {
    const build = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/canvas-cache-conflicts-harness.ts"],
        target: "browser",
        define: { "import.meta.env": "{}", "process.env.NODE_ENV": '"production"', __APP_VERSION__: '"test"', __APP_CHANGELOG__: '""' },
        plugins: [unusedFFmpegAssetUrls, { name: "alias", setup(builder) {
            builder.onResolve({ filter: /^@\// }, ({ path }) => ({ path: Bun.resolveSync("../src/" + path.slice(2), import.meta.dir) }));
        } }],
    });
    if (!build.success) throw new Error(build.logs.join("\n"));
    const script = await build.outputs.find((file) => file.path.endsWith(".js"))!.arrayBuffer();
    const child = Bun.spawn(["node", import.meta.dir + "/fixtures/canvas-cache-conflicts-driver.mjs"], {
        stdin: new Uint8Array(script), stdout: "pipe", stderr: "pipe",
    });
    const [output, errors, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    if (code !== 0) throw new Error(output + errors);
    console.log(output);
    expect(code).toBe(0);
}, 60_000);
