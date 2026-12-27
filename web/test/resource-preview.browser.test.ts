import { afterAll, beforeAll, expect, test } from "bun:test";
import { unusedFFmpegAssetUrls } from "./helpers/unused-ffmpeg-asset-urls";

let server: ReturnType<typeof Bun.serve>;
beforeAll(async () => {
    const build = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/resource-preview-harness.tsx"],
        target: "browser",
        define: { "import.meta.env": "{}", "process.env.NODE_ENV": '"production"', __APP_VERSION__: '"test"', __APP_CHANGELOG__: '""' },
        plugins: [unusedFFmpegAssetUrls, { name: "resource-preview", setup(builder) {
            builder.onLoad({ filter: /\.(css|svg|png|jpe?g|gif|webp|woff2?)$/ }, () => ({ contents: "export default ''", loader: "js" }));
            builder.onResolve({ filter: /^@\// }, ({ path }) => ({ path: Bun.resolveSync("../src/" + path.slice(2), import.meta.dir) }));
            builder.onLoad({ filter: /src[\\/]components[\\/]model-logo\.tsx$/ }, () => ({ contents: "export function ModelLogo() { return null; }", loader: "js" }));
        } }],
    });
    if (!build.success) throw new Error(build.logs.join("\n"));
    const script = await build.outputs.find((file) => file.path.endsWith(".js"))!.text();
    const frame = (size: string, video = false) => {
        const args = video
            ? ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-movflags", "empty_moov+frag_keyframe", "-f", "mp4"]
            : ["-frames:v", "1", "-vcodec", "mjpeg", "-f", "image2pipe"];
        const result = Bun.spawnSync([process.env.CANVAS_FFMPEG_PATH || "ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=" + size + ":duration=1", ...args, "pipe:1"]);
        if (result.exitCode) throw new Error(result.stderr.toString());
        return result.stdout;
    };
    const thumb = frame("192x108"), original = frame("1280x720"), video = frame("640x360", true);
    const ok = (data: unknown, headers?: HeadersInit) => Response.json({ code: 0, data, msg: "" }, { headers });
    const stats: unknown[] = [];
    const parts = new Set<number>();
    let identity = "";
    server = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(request) {
        const { pathname, search } = new URL(request.url);
        if (pathname === "/app.js") return new Response(script, { headers: { "Content-Type": "text/javascript" } });
        if (pathname === "/") {
            stats.length = 0;
            parts.clear();
            identity = "";
            return new Response('<meta name="dxtv-personal-account" content="account-a"><style>.gallery{display:grid;grid-template-columns:repeat(10,96px)}.gallery>div,img,.gallery video,.cached-resource-image-shell{display:block;width:96px;height:96px}</style><div id="root"></div><script type="module" src="/app.js"></script>', { headers: { "Content-Type": "text/html" } });
        }
        if (pathname === "/stats") return Response.json(stats);
        if (pathname === "/api/resources/uploads") {
            const { fileName } = await request.json() as { fileName: string };
            const key = request.headers.get("X-Idempotency-Key");
            if (!key || (identity && key !== identity)) return new Response(null, { status: 409 });
            identity = key;
            stats.push({ operation: "start", received: [...parts] });
            return ok({ uploadId: fileName.split(".")[0], chunkSize: 8 << 20, chunkCount: 7, received: [...parts] });
        }
        if (pathname.startsWith("/api/resources/uploads/")) {
            const [, , , , upload, stage, part] = pathname.split("/");
            if (request.method === "DELETE") {
                stats.push({ operation: "cancel", upload });
                parts.clear();
                return ok({ cancelled: true });
            }
            if (stage === "complete") {
                stats.push({ operation: "complete" });
                return parts.size === 7 ? ok({ resource: { id: "merged", size: 51 << 20, kind: "video", status: "ready" } }) : new Response(null, { status: 409 });
            }
            const index = Number(part);
            let bytes = 0;
            if (request.body) for await (const chunk of request.body) bytes += chunk.byteLength;
            stats.push({ operation: "put", index, bytes });
            if (upload === "cancel") return new Response(null, { status: 429, headers: { "Retry-After": "60" } });
            if (index === 0) await Bun.sleep(4400);
            parts.add(index);
            if (index === 1) return new Response(null, { status: 503 });
            return ok({ index });
        }
        const match = pathname.match(/^\/api\/(team\/)?resources\/([^/]+)(?:\/([^/]+))?$/);
        if (!match) return new Response(null, { status: 404 });
        const [, team, id, operation = "metadata"] = match;
        const range = request.headers.get("range");
        const authorized = team ? request.headers.get("Authorization") === "Bearer member-fixture" : Boolean(request.headers.get("X-DXTV-Personal-Account"));
        const access = request.headers.get("cookie")?.includes("playback=fixture") || false;
        const entry = { team: Boolean(team), id, operation, range, authorized, access, search, bytes: 0 };
        stats.push(entry);
        if (team && !authorized && !(operation === "file" && access)) return new Response(null, { status: 403 });
        if (id === "video-denied") return new Response(null, { status: 403 });
        if (operation === "thumbnail" && search === "?v=slow") await Bun.sleep(600);
        if (operation === "metadata") return ok({ resource: { id, playbackStatus: "", kind: "video", size: video.byteLength, status: "ready" } });
        if (operation === "playback-access") return ok({ expiresIn: 600 }, { "Set-Cookie": "playback=fixture; HttpOnly; SameSite=Strict; Path=/api/team/resources/" + id + "/file" });
        if (operation === "thumbnail" && search === "?v=unavailable") return new Response(null, { status: 503 });
        const isVideo = operation === "file" && id.startsWith("video");
        const data = operation === "thumbnail" ? thumb : isVideo ? video : original;
        const bytes = range?.match(/^bytes=(\d+)-(\d*)$/);
        const start = Number(bytes?.[1] || 0), end = Math.min(Number(bytes?.[2] || data.length - 1), data.length - 1);
        const headers = new Headers({ "Content-Type": isVideo ? "video/mp4" : "image/jpeg", "Accept-Ranges": "bytes", "Cache-Control": "no-store" });
        if (bytes) headers.set("Content-Range", "bytes " + start + "-" + end + "/" + data.length);
        entry.bytes = end - start + 1;
        return new Response(data.subarray(start, end + 1), { headers, status: bytes ? 206 : 200 });
    } });
}, 45000);
afterAll(() => { server?.stop(true); });

test("浏览器素材库缩略图、画布封面和播放器按需读取", async () => {
    const child = Bun.spawn(["node", "--test", "--test-reporter=spec", import.meta.dir + "/fixtures/resource-preview-driver.mjs"], {
        env: { ...process.env, BEEFTV_MEDIA_FIXTURE_URL: server.url.toString() }, stdout: "pipe", stderr: "pipe",
    });
    const [output, errors, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    if (code !== 0) throw new Error(output + errors);
    console.log(output);
    expect(code).toBe(0);
}, 90000);
