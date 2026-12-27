import { strict as assert } from "node:assert";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve, sep } from "node:path";
import { test } from "node:test";
import { build } from "vite";
import { chromium } from "playwright";

const root = resolve(import.meta.dirname, "..");
const enabled = process.env.BEEFTV_BROWSER_WORKER_TEST === "1";

function media(cwd, args, probe = false) {
    const exe = probe ? process.env.CANVAS_FFPROBE_PATH || "ffprobe" : process.env.CANVAS_FFMPEG_PATH || "ffmpeg";
    const r = spawnSync(exe, ["-v", "error", ...args], { cwd, windowsHide: true, maxBuffer: 8 * 1024 * 1024 });
    if (r.status !== 0) throw r.error ?? new Error(r.stderr.toString());
    return r.stdout;
}

function generateClips(dir) {
    for (const [name, color] of [["a", "red"], ["b", "lime"], ["c", "blue"], ["d", "blue"], ["e", "lime"], ["f", "red"]]) {
        media(dir, ["-f", "lavfi", "-i", "color=" + color + ":s=" + (name === "d" ? "144x90" : "160x90") + ":r=25:d=0.4",
            ...(["b","e","f"].includes(name) ? ["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=" +
                (name === "e" ? "1.4" : name === "f" ? "0.05" : "0.4"), "-c:a", "aac"] : ["-an"]),
            "-c:v", "libx264", "-pix_fmt", "yuv420p", name + ".mp4"]);
    }
}

async function openFixture(dir) {
    const outDir = join(dir, "dist");
    await build({
        configFile: false, root, cacheDir: join(dir, "vite-cache"), publicDir: false, logLevel: "error",
        define: { __BEEFTV_HEAVY_MEDIA_ENABLED__: "true", __APP_VERSION__: '"test"', __APP_CHANGELOG__: '""' },
        resolve: { alias: { "@": join(root, "src") } },
        build: { outDir, rolldownOptions: { input: join(root, "test/fixtures/canvas-ffmpeg-session-harness.html") } },
    });
    const server = createServer((req, res) => {
        const path = new URL(req.url, "http://127.0.0.1").pathname;
        const file = /^\/fixtures\/[abcdef]\.mp4$/.test(path) ? join(dir, path.slice(10)) :
            resolve(outDir, path === "/" ? "test/fixtures/canvas-ffmpeg-session-harness.html" : "." + path);
        if (!file.startsWith(dir + sep)) return res.writeHead(404).end();
        try {
            const type = { js: "text/javascript", wasm: "application/wasm", html: "text/html", mp4: "video/mp4" }[file.split(".").at(-1)];
            const data = readFileSync(file);
            res.writeHead(200, { "Content-Type": type ?? "application/octet-stream" }).end(data);
        } catch { res.writeHead(404).end(); }
    });
    await new Promise((resolve, reject) => server.once("error", reject).listen(0, "127.0.0.1", resolve));
    return server;
}

function verify(dir, name, channels) {
    const streams = JSON.parse(media(dir, ["-show_entries", "stream=codec_type,nb_frames,duration", "-of", "json", name], true)).streams;
    const video = streams.find(s => s.codec_type === "video");
    assert.equal(Number(video?.nb_frames), channels.length * 10, "每一镜都要保留所有帧");
    const expected = channels.length * 0.4;
    assert.ok(Math.abs(Number(video.duration) - expected) < 0.045, `画面时长 ${video.duration} 应为 ${expected}`);
    const audio = streams.find(s => s.codec_type === "audio");
    if (audio) assert.ok(Math.abs(Number(audio.duration) - expected) < 0.045, `音轨时长 ${audio.duration} 应为 ${expected}`);
    const rgb = media(dir, ["-i", name, "-an", "-vf", "fps=5/2,scale=1:1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]);
    assert.equal(rgb.length, channels.length * 3);
    channels.forEach((c, i) => assert.ok(rgb[3 * i + c] > 175, "颜色顺序不符 " + [...rgb]));
    if (channels.includes(1)) {
        assert.ok(streams.some(s => s.codec_type === "audio"), "中间片段的声音丢失");
        const data = media(dir, ["-i", name, "-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", "-"]);
        channels.forEach((c, i) => {
            let sum = 0;
            for (let j = 800; j < 2400; j++) sum += Math.abs(data.readInt16LE((i * 3200 + j) * 2));
            assert.ok(c === 1 ? sum / 1600 > 400 : sum / 1600 < 15, `第 ${i + 1} 镜静音区或音调区与原片不一致（${sum / 1600}）`);
        });
    }
}

test("真实浏览器合并按分镜顺序保留单镜、无声片段和有声片段的时间位置", { skip: !enabled, timeout: 120000 }, async () => {
    const dir = mkdtempSync(join(tmpdir(), "beeftv-ordered-clips-"));
    let server, browser;
    try {
        generateClips(dir);
        server = await openFixture(dir);
        const origin = "http://127.0.0.1:" + server.address().port;
        browser = await chromium.launch({ headless: true, executablePath: process.env.CHROME_PATH || undefined });
        const page = await browser.newPage();
        page.on("pageerror", e => console.error(e.message));
        await page.route("**/*", r => new URL(r.request().url()).origin === origin ? r.continue() : r.abort());
        await page.goto(origin);
        await page.waitForFunction(() => Boolean(window.canvasFfmpeg));
        const sequence = Array.from({ length: 100 }, (_, i) => i === 39 || i === 95 ? 1 : i % 2 ? 2 : 0);
        for (const [shots, channels] of [
            [["e", "c"], [1, 2]],
            [["e"], [1]],
            [["e", "f", "b"], [1, 0, 1]],
            [["c", "b", "a"], [2, 1, 0]],
            [["b"], [1]],
            [["a", "c"], [0, 2]],
            [["b", "d", "a"], [1, 2, 0]],
            [Array(100).fill("b"), Array(100).fill(1)],
            [sequence.map(i => "abc"[i]), sequence],
        ]) {
            const bytes = await page.evaluate(shots => window.canvasFfmpeg.mergeClips(shots), shots);
            const name = "out-" + shots.length + "-" + shots.at(-1) + ".mp4";
            writeFileSync(join(dir, name), Buffer.from(bytes));
            verify(dir, name, channels);
            console.log("checked", shots.length, "clips,", shots.length * 10, "frames with matching audio and visual order");
        }
    } finally {
        await browser?.close();
        if (server) await new Promise(done => server.close(done));
        rmSync(dir, { recursive: true, force: true });
    }
});
