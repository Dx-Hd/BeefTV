import { resolve } from "node:path";
import { expect, test } from "bun:test";

const root = resolve(import.meta.dir, "../src") + "/";
const image = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const step = "const step=(name,value)=>window.__mediaTest.step(name,value);";
const uploaded = JSON.stringify({ dataUrl: image, url: image, storageKey: "fixture-result", width: 320, height: 180, durationMs: 1000 });
const mocks: Record<string, string> = {
    "@/services/image-storage": `${step} export const uploadImage=async()=>step('uploadImage',${uploaded}); export const resolveImageUrl=async()=>step('resolveImageUrl',${JSON.stringify(image)}); export const getImageBlob=async()=>null;`,
    "@/services/file-storage": `${step} export const uploadMediaFile=async()=>step('uploadMediaFile',${uploaded}); export const resolveMediaUrl=async()=>step('resolveMediaUrl','fixture-video'); export const getMediaBlob=async()=>null;`,
    "@/services/api/video": `${step} export const storeGeneratedVideo=async()=>step('storeGeneratedVideo',${uploaded});`,
    "@/lib/canvas/canvas-image-data": `${step} export const cropDataUrl=async()=>step('cropDataUrl',${JSON.stringify(image)}); export const upscaleDataUrl=async()=>step('upscaleDataUrl',${JSON.stringify(image)}); export const splitDataUrl=async()=>step('splitDataUrl',[{row:0,column:0,dataUrl:${JSON.stringify(image)}},{row:0,column:1,dataUrl:${JSON.stringify(image)}}]);`,
    "@/lib/canvas/canvas-video-segment": `${step} export const cropVideo=async()=>step('cropVideo',new Blob(['fixture'])); export const trimVideoSegment=cropVideo; export const extractVideoAudio=cropVideo; export const removeAudioFromVideo=cropVideo;`,
    "@/lib/canvas/canvas-video-merge": `${step} export const warmFFmpeg=async()=>{}; export const mergeVideos=async()=>step('mergeVideos',new Blob(['fixture']));`,
    "@/lib/canvas/canvas-video-frame": `${step} export const captureVideoFrames=async()=>step('captureVideoFrames',{frames:[{timeMs:0,blob:new Blob(['fixture'])}],failures:[]}); export const resolveVideoFramePresetTimeMs=()=>0;`,
    "@/lib/canvas/canvas-media-persist": "export class CanvasMediaReadbackConflictError extends Error {} export class CanvasMediaReadbackUnconfirmedError extends Error {} export async function readSavedCanvasMediaProject(){} export async function persistOwnedCanvasMediaNodes(){window.__mediaTest.persisted++;return true;}",
    "@/lib/canvas/canvas-project-generation": `${step} export * from ${JSON.stringify(root + "lib/canvas/canvas-project-generation.ts")}; export const buildGenerationConfig=(config)=>config; export const buildImageGenerationMetadata=()=>({}); export const nodeReferenceImage=()=>({id:'source',dataUrl:${JSON.stringify(image)}}); export async function runBackendCanvasGenerationTask(input){const value=await step('createTask',{images:[{dataUrl:${JSON.stringify(image)}}]});input.onTaskCreated?.({id:'original-task'});return value;}`,
    "@/lib/model-capabilities": "export const modelCapabilityConfigFor=()=>({image:{references:{maskSupported:true}}});",
    "@/lib/model-selection": "export const defaultImageParamsForModel=()=>({size:'1024x1024',quality:'high',transparentBackground:'false'}); export const resolveMaskEditModel=(c)=>c?.imageModel||c?.model||''; export const normalizeMaskEditQuality=(q)=>q||'high'; export const normalizeMaskEditSize=(s)=>s||'1024x1024';",
    "@/stores/use-config-store": "export const defaultConfig={model:'fixture-model',imageModel:'fixture-model',count:'1',quality:'high',size:'1024x1024'}; export const useEffectiveConfig=()=>defaultConfig; export const useConfigStore=(select)=>select({isAiConfigReady:()=>true}); export const resolveModelRequestConfig=()=>({interfaceType:'openai-image'});",
    "@/lib/canvas/canvas-emotion": `${step} export * from ${JSON.stringify(root + "lib/canvas/canvas-emotion.ts")}; export const compositeEmotionImage=async()=>step('compositeEmotionImage',${JSON.stringify(image)});`,
};

test("媒体操作在画布切换、关闭和失败后保持原目标隔离", async () => {
    const build = await Bun.build({ entrypoints: [import.meta.dir + "/fixtures/canvas-media-owner-harness.tsx"], target: "browser", define: { "import.meta.env.DEV": "false", "import.meta.env.PROD": "true", "import.meta.env.MODE": '"production"', "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"', "process.env.NODE_ENV": '"production"' }, plugins: [{ name: "media-boundaries", setup(builder) {
        builder.onResolve({ filter: /^@ffmpeg\/core(?:\/wasm)?\?url$/ }, args => ({ path: args.path, namespace: "unused-ffmpeg-asset" }));
        builder.onLoad({ filter: /.*/, namespace: "unused-ffmpeg-asset" }, () => ({ contents: "export default ''", loader: "js" }));
        builder.onResolve({ filter: /^@\// }, args => {
            if (/[/\\]use-canvas-(?:media|video|image)-tools\.ts$/.test(args.importer) && mocks[args.path]) return { path: args.path, namespace: "media-boundary" };
            return { path: Bun.resolveSync("../src/" + args.path.slice(2), import.meta.dir) };
        });
        builder.onLoad({ filter: /.*/, namespace: "media-boundary" }, args => ({ contents: mocks[args.path], loader: "js" }));
        builder.onLoad({ filter: /\.(css|svg|png|jpe?g|gif|webp|woff2?)$/ }, () => ({ contents: "export default ''", loader: "js" }));
    } }] });
    if (!build.success) throw new Error(build.logs.join("\n"));
    const script = await build.outputs[0]!.text();
    const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: request => new URL(request.url).pathname === "/harness.js"
        ? new Response(script, { headers: { "Content-Type": "application/javascript" } })
        : new Response('<!doctype html><meta charset="utf-8"><div id="root"></div><script type="module" src="/harness.js"></script>', { headers: { "Content-Type": "text/html; charset=utf-8" } }) });
    try {
        const child = Bun.spawn(["node", resolve(import.meta.dir, "fixtures/canvas-media-owner-browser-driver.mjs"), server.url.toString()], { stdout: "pipe", stderr: "pipe" });
        const [exitCode, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (exitCode !== 0) throw new Error(`浏览器回归失败 (${exitCode})\n${stdout}\n${stderr}`);
        expect(stdout).toContain("canvas media ownership: 51 cases passed");
    } finally { server.stop(true); }
}, 180_000);
