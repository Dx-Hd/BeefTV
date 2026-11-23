import { mkdirSync, mkdtempSync, realpathSync, rmSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const systemNames = ["PATH", "Path", "SystemRoot", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "HOMEDRIVE", "HOMEPATH", "ProgramFiles", "ProgramFiles(x86)"];
const testNames = ["BEEFTV_WORKFLOW_TEST_PARENT", "BEEFTV_WORKFLOW_TEST_GO", "BEEFTV_WORKFLOW_TEST_GO_CACHE"];
const allowedNames = new Set([...systemNames, ...testNames]);
for (const key of Object.keys(process.env)) if (!allowedNames.has(key)) delete process.env[key];

const { default: react } = await import("@vitejs/plugin-react");
const { build } = await import("vite");
const web = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repository = resolve(web, "..");
const parent = process.env.BEEFTV_WORKFLOW_TEST_PARENT || "V:/";
const go = process.env.BEEFTV_WORKFLOW_TEST_GO || join(process.env.USERPROFILE || "", "sdk", "go", "bin", "go.exe");
const goCache = process.env.BEEFTV_WORKFLOW_TEST_GO_CACHE || "V:/go-cache";
const prefix = "workflow-mixed-real-browser-";
const realParent = realpathSync(parent);
const sandbox = mkdtempSync(join(parent, prefix));
const initialSandbox = realpathSync(sandbox);
const child = relative(realParent, initialSandbox);
if (!child || isAbsolute(child) || dirname(child) !== "." || !basename(child).startsWith(prefix)) throw new Error("隔离测试目录不在预期的临时根内");

try {
    const temporary = join(sandbox, "tmp");
    const output = join(sandbox, "web");
    mkdirSync(temporary, { recursive: true });
    Object.assign(process.env, { TEMP: temporary, TMP: temporary, TMPDIR: temporary });
    await build({
        root: web, logLevel: "warn", configFile: false, envFile: false, publicDir: false,
        cacheDir: join(sandbox, "vite-cache"), base: "./", plugins: [react()],
        resolve: { alias: { "@": resolve(web, "src") } },
        define: { __APP_VERSION__: '"isolated-test"', __APP_CHANGELOG__: '""', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false" },
        build: { outDir: output, emptyOutDir: false, assetsDir: "static", rolldownOptions: { input: { app: join(web, "index.html"), team: join(web, "team.html") } } },
    });
    const environment = {};
    for (const key of systemNames) {
        const value = process.env[key];
        if (value !== undefined) environment[key] = value;
    }
    Object.assign(environment, {
        TEMP: temporary, TMP: temporary, TMPDIR: temporary, GOTMPDIR: temporary, GOCACHE: goCache,
        GOTOOLCHAIN: "local", GOENV: "off", GOPROXY: "off", GOSUMDB: "off", GIN_MODE: "release",
        TEAM_WORKFLOW_MIXED_RUN_DIR: sandbox, TEAM_WORKFLOW_MIXED_WEB_BUILD: output,
    });
    const result = spawnSync(go, ["test", "./internal/bootstrap", "-run", "^TestTeamWorkflowMixedBrowserIsolated$", "-count=1", "-timeout=6m", "-v"], {
        cwd: join(repository, "backend"), env: environment, stdio: "inherit", windowsHide: true, timeout: 390000,
    });
    if (result.error) throw result.error;
    if (result.status !== 0) throw new Error(`隔离团队工作流浏览器测试退出状态 ${result.status}`);
} finally {
    const finalSandbox = realpathSync(sandbox);
    const finalChild = relative(realParent, finalSandbox);
    if (finalSandbox !== initialSandbox || !finalChild || isAbsolute(finalChild) || dirname(finalChild) !== "." || !basename(finalChild).startsWith(prefix)) throw new Error("隔离测试目录已变化，未清理");
    rmSync(finalSandbox, { recursive: true, force: true });
}
