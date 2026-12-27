import { test, expect } from "bun:test";
import { unusedFFmpegAssetUrls } from "./helpers/unused-ffmpeg-asset-urls";

test("multi-output recovery reuses a receipt and binds the confirmed candidates", async () => {
    const built = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/canvas-multi-output-recovery-harness.tsx"],
        target: "browser", define: { "import.meta.env": "{}", "process.env.NODE_ENV": '"production"' },
        plugins: [unusedFFmpegAssetUrls, { name: "canvas-test", setup(builder) {
            builder.onResolve({ filter: /^@\// }, args => ({ path: Bun.resolveSync("../src/" + args.path.slice(2), import.meta.dir) }));
            builder.onLoad({ filter: /\.(css|svg|png|jpe?g|gif|webp|woff2?)$/ }, () => ({ contents: "export default ''", loader: "js" }));
        } }],
    });
    if (!built.success) throw new Error(built.logs.join("\n"));
    const script = await built.outputs.find(output => output.path.endsWith(".js"))!.arrayBuffer();
    const child = Bun.spawn(["node", import.meta.dir + "/fixtures/canvas-multi-output-recovery-driver.mjs"], {
        stdin: new Uint8Array(script), stdout: "pipe", stderr: "pipe",
    });
    const [output, errors, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    if (code !== 0) throw new Error(output + errors);
    expect(code).toBe(0);
}, 60_000);
