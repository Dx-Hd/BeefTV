import { mkdirSync, mkdtempSync, realpathSync, rmSync, statSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

// 只保留系统与显式测试变量，避免加载应用 .env 或真实凭据。
const systemNames = ["PATH", "Path", "SystemRoot", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "HOMEDRIVE", "HOMEPATH", "ProgramFiles", "ProgramFiles(x86)"];
const allowedNames = new Set([...systemNames, "BEEFTV_AUDIO_TEST_PARENT", "BEEFTV_AUDIO_TEST_GO", "BEEFTV_AUDIO_TEST_GO_CACHE"]);
for (const key of Object.keys(process.env)) if (!allowedNames.has(key)) delete process.env[key];
const { default: react } = await import("@vitejs/plugin-react");
const { build } = await import("vite");
const web = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const parent = process.env.BEEFTV_AUDIO_TEST_PARENT || "V:/";
const go = process.env.BEEFTV_AUDIO_TEST_GO || join(process.env.USERPROFILE || "", "sdk", "go", "bin", "go.exe");
const goCache = process.env.BEEFTV_AUDIO_TEST_GO_CACHE || "V:/go-cache";
if (!statSync(parent).isDirectory() || !statSync(goCache).isDirectory()) throw new Error("Existing isolated parent and Go cache required");
const realParent = realpathSync(parent);
const prefix = "character-audio-browser-";
const sandbox = mkdtempSync(join(parent, prefix));
const initialSandbox = realpathSync(sandbox);
function verifySandbox() {
    const actual = realpathSync(sandbox);
    const child = relative(realParent, actual);
    if (actual !== initialSandbox || !child || isAbsolute(child) || dirname(child) !== "." || !basename(child).startsWith(prefix)) throw new Error("Isolated directory changed; refusing cleanup");
    return actual;
}
try {
    verifySandbox();
    const temporary = join(sandbox, "tmp");
    const output = join(sandbox, "web");
    mkdirSync(temporary);
    Object.assign(process.env, { TEMP: temporary, TMP: temporary, TMPDIR: temporary });
    await build({
        root: web, logLevel: "warn", configFile: false, envFile: false, publicDir: false,
        cacheDir: join(sandbox, "vite-cache"), base: "./", plugins: [react()],
        resolve: { alias: { "@": resolve(web, "src") } },
        define: { __APP_VERSION__: '"isolated-test"', __APP_CHANGELOG__: '""', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false" },
        build: { outDir: output, emptyOutDir: false, assetsDir: "static", rolldownOptions: { input: { app: join(web, "index.html"), team: join(web, "team.html") } } },
    });
    const environment = {};
    for (const key of systemNames) if (process.env[key] !== undefined) environment[key] = process.env[key];
    Object.assign(environment, {
        TEMP: temporary, TMP: temporary, TMPDIR: temporary, GOTMPDIR: temporary, GOCACHE: goCache,
        GOTOOLCHAIN: "local", GOENV: "off", GOPROXY: "off", GOSUMDB: "off", GIN_MODE: "release",
        TEAM_AUDIO_RUN_DIR: sandbox, TEAM_AUDIO_WEB_BUILD: output,
    });
    const result = spawnSync(go, ["test", "-mod=readonly", "./internal/bootstrap", "-run", "^TestTeamCharacterAudioBrowserIsolated$", "-count=1", "-timeout=7m", "-v"], {
        cwd: resolve(web, "../backend"), env: environment, stdio: "inherit", windowsHide: true, timeout: 450000,
    });
    if (result.error) throw result.error;
    if (result.status !== 0) throw new Error(`Isolated character audio test exited ${result.status}`);
} finally {
    rmSync(verifySandbox(), { recursive: true, force: true });
}
