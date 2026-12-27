import { afterAll, beforeAll, expect, test } from "bun:test";
import { compileAppStyles } from "./helpers/app-styles";
import { unusedFFmpegAssetUrls } from "./helpers/unused-ffmpeg-asset-urls";

let server: ReturnType<typeof Bun.serve>;
beforeAll(async () => {
    const build = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/canvas-storyboard-composition-harness.tsx"],
        target: "browser",
        define: { "import.meta.env": "{}", "process.env.NODE_ENV": '"production"', __APP_VERSION__: '"test"', __APP_CHANGELOG__: '""' },
        plugins: [unusedFFmpegAssetUrls, { name: "storyboard-composition", setup(builder) {
            builder.onResolve({ filter: /^@\// }, ({ path }) => ({ path: Bun.resolveSync("../src/" + path.slice(2), import.meta.dir) }));
            builder.onLoad({ filter: /src[\\/]components[\\/]model-logo\.tsx$/ }, () => ({ contents: "export function ModelLogo() { return null; }", loader: "js" }));
            // Keep the page, planner and video hook real. Only the encoder and the storage boundary are fixtures.
            builder.onLoad({ filter: /[\\/]canvas-video-merge\.ts$/ }, () => ({
                contents: "export const mergeVideos = (inputs) => window.media.merge(inputs); export const loadFFmpeg = async () => {}; export const warmFFmpeg = loadFFmpeg;", loader: "js",
            }));
            builder.onLoad({ filter: /[\\/]services[\\/]api[\\/]video\.ts$/ }, () => ({
                contents: "export const storeGeneratedVideo = () => window.media.store();", loader: "js",
            }));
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

test("分镜合成菜单、选版、预览与异步写回", async () => {
    const child = Bun.spawn(["node", "--test", "--test-reporter=spec", import.meta.dir + "/fixtures/canvas-storyboard-composition-driver.mjs"], {
        env: { ...process.env, BEEFTV_CUT_FIXTURE_URL: server.url.toString() }, stdout: "pipe", stderr: "pipe",
    });
    const [output, errors, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    if (code !== 0) throw new Error(output + errors);
    console.log(output);
    expect(code).toBe(0);
}, 90000);
