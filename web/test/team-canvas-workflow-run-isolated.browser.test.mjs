import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { spawn } from "node:child_process";
import { createServer as createPortServer } from "node:net";
import { createServer } from "vite";

test("团队工作流同一画布隔离浏览器回归", { timeout: 600000 }, async () => {
    const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
    const sandbox = mkdtempSync(path.join(tmpdir(), "team-workflow-browser-"));
    const probe = createPortServer();
    await new Promise((resolve, reject) => { probe.once("error", reject); probe.listen(0, "127.0.0.1", resolve); });
    const port = probe.address().port;
    await new Promise((resolve, reject) => probe.close(error => error ? reject(error) : resolve()));
    const vite = await createServer({
        root, configFile: false, envFile: false, envDir: sandbox, envPrefix: "WORKFLOW_FIXTURE_ONLY_", publicDir: false,
        cacheDir: path.join(sandbox, "vite"), resolve: { alias: { "@": path.join(root, "src") } }, esbuild: { jsx: "automatic" },
        define: { __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", __APP_VERSION__: '"fixture"' },
        server: { host: "127.0.0.1", port, strictPort: true, watch: { ignored: ["**/*"] } }, logLevel: "silent",
    });
    try {
        await vite.listen();
        const address = vite.httpServer.address();
        const origin = `http://127.0.0.1:${address.port}`;
        const env = { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", TEMP: sandbox, TMP: sandbox, TEAM_WORKFLOW_FIXTURE_URL: origin };
        const args = ["--test", "--test-concurrency=1"];
        if (process.env.TEAM_WORKFLOW_TEST_PATTERN) args.push(`--test-name-pattern=${process.env.TEAM_WORKFLOW_TEST_PATTERN}`);
        args.push("test/team-canvas-workflow-run.browser.test.mjs");
        const child = spawn(process.execPath, args, { cwd: root, env });
        let stdout = "", stderr = "";
        child.stdout.on("data", chunk => { stdout += chunk; });
        child.stderr.on("data", chunk => { stderr += chunk; });
        const code = await new Promise((resolve, reject) => { child.on("error", reject); child.on("close", resolve); });
        assert.equal(code, 0, `${stdout}\n${stderr}`);
        if (!process.env.TEAM_WORKFLOW_TEST_PATTERN) assert.doesNotMatch(stdout, /# skipped [1-9]/);
        console.log(stdout);
    } finally {
        await vite.close();
    }
});
