import { test } from "node:test";
import { execFile } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer as createNetServer } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { createServer } from "vite";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("团队生成反馈在隔离画布中可见并保留原操作", { timeout: 360000 }, async () => {
    const sandbox = await mkdtemp(path.join(tmpdir(), "team-generation-feedback-"));
    const port = await new Promise((resolve, reject) => {
        const server = createNetServer();
        server.once("error", reject);
        server.listen(0, "127.0.0.1", () => { const port = server.address().port; server.close((error) => error ? reject(error) : resolve(port)); });
    });
    const vite = await createServer({ root, configFile: false, envDir: sandbox, cacheDir: path.join(sandbox, "vite-cache"), envPrefix: "SYNTHETIC_FIXTURE_", resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" }, server: { host: "127.0.0.1", port, strictPort: true, watch: { ignored: ["**/*"] } }, logLevel: "silent" });
    try {
        await vite.listen();
        const origin = `http://127.0.0.1:${vite.httpServer.address().port}`;
        const run = promisify(execFile);
        const environment = { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", TEMP: process.env.TEMP || sandbox, TMP: process.env.TMP || sandbox, USERPROFILE: process.env.USERPROFILE || "", LOCALAPPDATA: process.env.LOCALAPPDATA || sandbox };
        const browserTests = process.env.TEAM_FEEDBACK_STORYBOARD_ONLY ? ["test/team-canvas-storyboard-generation.browser.test.mjs"] : process.env.TEAM_FEEDBACK_LEGACY_ONLY ? ["test/team-legacy-recovery.browser.test.mjs"] : process.env.TEAM_FEEDBACK_CONVERSION_ONLY ? ["test/team-conversion-generation.browser.test.mjs"] : ["test/team-unified-generation.browser.test.mjs", "test/team-canvas-text-generation.browser.test.mjs", "test/team-canvas-storyboard-generation.browser.test.mjs", "test/team-canvas-batch-table-generation.browser.test.mjs", "test/team-canvas-asset-generation.browser.test.mjs", "test/team-conversion-generation.browser.test.mjs"];
        if (!process.env.TEAM_FEEDBACK_REAL_ONLY) await run(process.execPath, ["--test", "--test-concurrency=1", ...browserTests], {
            cwd: root,
            timeout: 300000,
            maxBuffer: 4 * 1024 * 1024,
            env: { ...environment, TEAM_UNIFIED_FIXTURE_URL: origin },
        });
        if (process.env.TEAM_FEEDBACK_GO) {
            const report = path.join(sandbox, "fixture-task-states.json");
            await run(process.env.TEAM_FEEDBACK_GO, ["test", "./internal/bootstrap", "-run", "^TestTeamBrowserBatchDelivery$", "-count=1"], {
                cwd: path.resolve(root, "../backend"),
                timeout: 240000,
                maxBuffer: 4 * 1024 * 1024,
                env: { ...environment, GOENV: "off", GOPROXY: "off", GOSUMDB: "off", GIN_MODE: "release", TEAM_BROWSER_VITE_URL: origin, TEAM_STATUS_REPORT: report },
            }).catch(async (error) => { const states = await readFile(report, "utf8").catch(() => "unavailable"); throw new Error(`isolated backend integration failed; synthetic task states: ${states}\n${String(error.stdout || "").slice(-6000)}\n${error.stderr || ""}`); });
            const states = await readFile(report, "utf8").catch(() => "unavailable");
            process.stdout.write(`synthetic task states: ${states}\n`);
        }
    } finally {
        await vite.close();
        await rm(sandbox, { recursive: true, force: true });
    }
});
