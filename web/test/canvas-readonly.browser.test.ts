import { expect, test } from "bun:test";

const build = await Bun.build({
    entrypoints: [import.meta.dir + "/fixtures/canvas-readonly-harness.tsx"],
    target: "browser",
    format: "esm",
    define: { "import.meta.env": "{}", "process.env.NODE_ENV": '"production"' },
    plugins: [{ name: "isolate-canvas", setup(builder) {
        builder.onResolve({ filter: /^@ffmpeg\/core(?:\/wasm)?\?url$/ }, () => ({ path: "ffmpeg-url", namespace: "test-stub" }));
        builder.onLoad({ filter: /^ffmpeg-url$/, namespace: "test-stub" }, () => ({ contents: "export default '/unused-ffmpeg-fixture'", loader: "js" }));
        builder.onResolve({ filter: /^@\/services\/team-canvas-asset$/ }, () => ({ path: "team-asset", namespace: "test-stub" }));
        builder.onResolve({ filter: /^@\/services\/file-storage$/ }, args => args.importer.replaceAll("\\", "/").endsWith("/use-canvas-upload.ts") ? { path: "upload-file", namespace: "test-stub" } : undefined);
        builder.onResolve({ filter: /^@\/services\/project-asset-sync$/ }, args => args.importer.replaceAll("\\", "/").endsWith("/use-canvas-upload.ts") ? { path: "upload-asset", namespace: "test-stub" } : undefined);
        builder.onLoad({ filter: /^team-asset$/, namespace: "test-stub" }, () => ({ contents: "export async function persistTeamCanvasAsset() { throw new Error('unexpected asset write'); }", loader: "js" }));
        builder.onLoad({ filter: /^upload-file$/, namespace: "test-stub" }, () => ({ contents: `export function uploadMediaFile(file, kind, progress) { window.uploadPhase = 'transport'; window.uploadProgress = () => progress?.(file.size, file.size); return new Promise(resolve => { window.finishTransport = () => resolve({ storageKey: 'resource:fixture', url: 'data:audio/wav;base64,AAAA', mimeType: file.type, bytes: file.size, durationMs: 1000 }); }); }`, loader: "js" }));
        builder.onLoad({ filter: /^upload-asset$/, namespace: "test-stub" }, () => ({ contents: `export function ensureCanvasNodeAsset(options) { window.uploadPhase = 'asset'; window.uploadAssetSignal = options.signal; return new Promise(resolve => { window.finishAsset = () => resolve({ assetId: 'fixture-asset', created: true, confirmed: true, linkedToProject: false }); }); }`, loader: "js" }));
        builder.onLoad({ filter: /src[\\/]components[\\/]video-player\.tsx$/ }, () => ({ contents: 'import React from "react"; export function VideoPlayer() { return React.createElement("video", { "data-testid": "synthetic-video" }); }', loader: "js" }));
        builder.onLoad({ filter: /src[\\/]components[\\/]model-logo\.tsx$/ }, () => ({ contents: "export function ModelLogo() { return null; }", loader: "js" }));
        builder.onLoad({ filter: /\.(css|svg|png|jpe?g|gif|webp|woff2?)$/ }, () => ({ contents: "export default ''", loader: "js" }));
        builder.onResolve({ filter: /^@\// }, args => ({ path: Bun.resolveSync("../src/" + args.path.slice(2), import.meta.dir) }));
    } }],
});
if (!build.success) throw new Error(build.logs.join("\n"));
const script = await build.outputs[0].text();

test("只读节点允许浏览并阻止写回，编辑模式保持可用", async () => {
    const child = Bun.spawn(["node", import.meta.dir + "/fixtures/canvas-readonly-browser-driver.mjs"], { stdin: "pipe", stdout: "pipe", stderr: "pipe" });
    child.stdin.write(script);
    child.stdin.end();
    const [stdout, stderr, exitCode] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    if (exitCode !== 0) throw new Error(`${stdout}\n${stderr}`);
    expect(stdout).toContain("只读画布行为验证通过");
}, 60000);
