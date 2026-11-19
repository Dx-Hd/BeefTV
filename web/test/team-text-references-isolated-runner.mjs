import { mkdirSync, mkdtempSync, realpathSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import react from "@vitejs/plugin-react";
import { build } from "vite";

const web = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repository = resolve(web, "..");
const directRoot = process.env.BEEFTV_TEST_ROOT;
const existingRoot = process.env.BEEFTV_TEST_EXISTING_ROOT;
if (!directRoot) throw new Error("BEEFTV_TEST_ROOT must point to an isolated test directory");
const parent = resolve(directRoot);
const go = process.env.BEEFTV_TEST_GO || "go";
const bun = process.env.BEEFTV_TEST_BUN || (process.platform === "win32" ? join(process.env.APPDATA, "npm", "node_modules", "bun", "bin", "bun.exe") : "bun");
const goCache = process.env.BEEFTV_TEST_GO_CACHE;
const allowed = new Set(["PATH", "Path", "SystemRoot", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "HOMEDRIVE", "HOMEPATH", "ProgramFiles", "ProgramFiles(x86)"]);
for (const key of Object.keys(process.env)) if (!allowed.has(key)) delete process.env[key];
mkdirSync(parent, { recursive: true });
const root = existingRoot ? resolve(existingRoot) : mkdtempSync(join(parent, "text-reference-"));
const actual = realpathSync(root);
if (existingRoot && (dirname(actual) !== realpathSync(parent) || !basename(actual).startsWith("text-reference-"))) throw new Error("Build is outside the isolated test root");
const temporary = join(root, "tmp");
const cache = goCache ? resolve(goCache) : join(root, "go-cache");
const output = join(root, "web");
mkdirSync(temporary, { recursive: true });
mkdirSync(cache, { recursive: true });
Object.assign(process.env, {
    TEMP: temporary,
    TMP: temporary,
    TMPDIR: temporary,
    GOTMPDIR: temporary,
    GOCACHE: cache,
    XDG_CACHE_HOME: join(root, "cache"),
    GOTOOLCHAIN: "local",
    GOENV: "off",
    GOPROXY: "off",
    GOSUMDB: "off",
    GIN_MODE: "release",
    TEAM_TEXT_REFERENCE_RUN_DIR: root,
    TEAM_TEXT_REFERENCE_WEB_BUILD: output,
});
console.log(`Isolated test data: ${root}`);
if (!existingRoot) await build({
    root: web,
    logLevel: "warn",
    configFile: false,
    envFile: false,
    publicDir: false,
    cacheDir: join(root, "vite-cache"),
    base: "./",
    plugins: [react()],
    resolve: { alias: { "@": resolve(web, "src") } },
    define: { __APP_VERSION__: JSON.stringify("isolated-test"), __BEEFTV_HEAVY_MEDIA_ENABLED__: "false" },
    build: {
        outDir: output,
        emptyOutDir: false,
        assetsDir: "static",
        rolldownOptions: { input: { app: join(web, "index.html"), team: join(web, "team.html") } },
    },
});
const run = (command, args, cwd) => {
    const result = spawnSync(command, args, { cwd, env: process.env, stdio: "inherit", windowsHide: true });
    if (result.error) throw result.error;
    if (result.status !== 0) throw new Error(`${command} exited with status ${result.status}`);
};
run(go, ["test", "-mod=readonly", "./internal/bootstrap", "-run", "^TestTeamTextReferencesIsolatedBrowser$", "-count=1", "-timeout=12m", "-v"], join(repository, "backend"));
run(bun, ["--no-env-file", "test", "test/canvas-node-generation-mentions.test.ts", "test/canvas-text-mention.test.ts"], web);
