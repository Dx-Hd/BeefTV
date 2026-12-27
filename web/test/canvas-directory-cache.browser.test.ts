import { afterAll, beforeAll, expect, test } from "bun:test";
import { compileAppStyles } from "./helpers/app-styles";
import { unusedFFmpegAssetUrls } from "./helpers/unused-ffmpeg-asset-urls";

let server: ReturnType<typeof Bun.serve>;
beforeAll(async () => {
    const build = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/canvas-directory-cache-harness.tsx"],
        target: "browser",
        define: { "import.meta.env": "{}", "process.env.NODE_ENV": '"production"', __APP_VERSION__: '"test"', __APP_CHANGELOG__: '""' },
        plugins: [unusedFFmpegAssetUrls, { name: "canvas-directory-cache", setup(builder) {
            // The editor preload expands the whole app and imports Vite-only drawing assets.
            builder.onLoad({ filter: /[\\/]workspace-route-modules\.ts$/ }, () => ({ contents: "export const loadCanvasProjectPage=async()=>{};", loader: "js" }));
            builder.onResolve({ filter: /^@\// }, ({ path }) => ({ path: Bun.resolveSync("../src/" + path.slice(2), import.meta.dir) }));
            builder.onLoad({ filter: /src[\\/]components[\\/]model-logo\.tsx$/ }, () => ({ contents: "export function ModelLogo() { return null; }", loader: "js" }));
        } }],
    });
    if (!build.success) throw new Error(build.logs.join("\n"));
    const script = await build.outputs.find((file) => file.path.endsWith(".js"))!.text();
    const css = await compileAppStyles();
    server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch(request) {
        switch (new URL(request.url).pathname) {
            case "/app.js": return new Response(script, { headers: { "Content-Type": "text/javascript" } });
            case "/app.css": return new Response(css, { headers: { "Content-Type": "text/css" } });
            case "/": return new Response('<link rel="stylesheet" href="/app.css"><div id="root"></div><script type="module" src="/app.js"></script>', { headers: { "Content-Type": "text/html" } });
            default: return new Response(null, { status: 404 });
        }
    } });
}, 45000);
afterAll(() => { server?.stop(true); });

test("浏览器画布缓存、目录及并发写入", async () => {
    const child = Bun.spawn(["node", "--test", "--test-reporter=spec", import.meta.dir + "/fixtures/canvas-directory-cache-driver.mjs"], {
        env: { ...process.env, BEEFTV_CACHE_FIXTURE_URL: server.url.toString() }, stdout: "pipe", stderr: "pipe",
    });
    const [output, errors, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    if (code !== 0) throw new Error(output + errors);
    console.log(output);
    expect(code).toBe(0);
}, 90000);
