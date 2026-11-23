import { expect, test } from "bun:test";

const build = await Bun.build({
    entrypoints: [import.meta.dir + "/fixtures/assistant-stop-harness.tsx"],
    target: "browser",
    define: {
        "import.meta.env.DEV": "false", "import.meta.env.PROD": "true", "import.meta.env.MODE": '"production"',
        "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"', "process.env.NODE_ENV": '"production"',
    },
    plugins: [{ name: "test-source", setup(builder) {
        builder.onResolve({ filter: /^@\/services\/assistant-canvas-save$/ }, () => ({ path: "save", namespace: "assistant-fixture" }));
        builder.onLoad({ filter: /^save$/, namespace: "assistant-fixture" }, () => ({ contents: "export async function saveCanvasForAssistant() {}", loader: "js" }));
        builder.onResolve({ filter: /^@\// }, args => ({ path: Bun.resolveSync("../src/" + args.path.slice(2), import.meta.dir) }));
    } }],
});
if (!build.success) throw new Error(build.logs.join("\n"));
const script = await build.outputs.find(output => output.path.endsWith(".js"))!.text();

test("团队助手默认静默，显式启用后仅访问团队接口，个人会话仍可读取", async () => {
    const child = Bun.spawn(["node", import.meta.dir + "/fixtures/assistant-team-gate-driver.mjs"], { stdin: "pipe", stdout: "pipe", stderr: "pipe" });
    child.stdin.write(script);
    child.stdin.end();
    const [stdout, stderr, exitCode] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    if (exitCode !== 0) throw new Error(`${stdout}\n${stderr}`);
    expect(stdout).toContain("助手启用门禁验证通过");
}, 60000);
