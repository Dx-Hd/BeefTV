import { afterAll, beforeAll, expect, test } from "bun:test";
import { build as buildCss } from "vite";
import { unusedFFmpegAssetUrls } from "./helpers/unused-ffmpeg-asset-urls";
let server: ReturnType<typeof Bun.serve>;
const requests: string[] = [];
let workflow: Record<string, unknown> | undefined;
let scope: "personal" | "team" | undefined;
let changed = false;
const pages: number[] = [];

async function paged(request: Request, path: string) {
    const prefix = scope === "personal" ? "/api/canvas-workflows" : "/api/team/canvas-workflows";
    const switched = scope === "team" ? request.headers.get("authorization") === "Bearer other-session" : request.headers.get("X-DXTV-Personal-Account") === "other-account";
    if (request.method !== "GET" || !switched && request.headers.get("authorization") !== (scope === "team" ? "Bearer fixture-session" : null)) {
        return Response.json({ code: 403, msg: "unexpected session" }, { status: 403 });
    }
    const row = (n: number) => ({
        id: `${scope}-${n}`, name: `模板${n}${n === 500 && changed ? "（新版）" : ""}`, description: "", revision: 1,
        definition: { version: 1, nodes: [{ id: "input", role: "input", mediaType: "text", title: "剧情" }], edges: [], outputNodeIds: ["input"], presentationVersion: 1 },
        createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z",
    });
    if (path === `${prefix}/${scope}-0/editor`) return Response.json({ code: 0, data: { workflow: row(0), operations } });
    const query = new URL(request.url).searchParams;
    const cursor = query.get("cursor");
    if (switched) {
        if (cursor) return Response.json({ code: 400, msg: "stale workspace cursor" }, { status: 400 });
        return Response.json({ code: 0, data: { workflows: [{ ...row(999), name: "新工作区模板" }] } });
    }
    const start = cursor ? Number(cursor.split("-")[1]) : 0;
    if (path !== prefix || query.get("limit") !== "100" || cursor && cursor !== `${scope}-${start}-${Number(changed)}`) {
        return Response.json({ code: 400, msg: "unexpected cursor" }, { status: 400 });
    }
    pages.push(start);
    if (scope === "team" && start === 100 && !changed) {
        changed = true;
        return Response.json({ code: 409, msg: "version changed" }, { status: 409 });
    }
    const workflows = Array.from({ length: Math.min(100, 501 - start) }, (_, i) => row(500 - start - i));
    const nextCursor = start < 500 ? `${scope}-${start + 100}-${Number(changed)}` : undefined;
    // 已取消的上一组请求可延后结束，等待后不能再读取或写入其他场景的状态。
    if (start === 100) await Bun.sleep(pages.includes(500) ? 2_000 : 180);
    return Response.json({ code: 0, data: { workflows, nextCursor } });
}

const operations = [{
    id: "generate.image", version: 1, name: "生成图片", outputType: "image",
    inputs: [{ id: "prompt", label: "提示词", mediaType: "text", required: false, multiple: true }],
    fields: [
        { key: "modelOption", label: "模型", type: "select", options: [{ label: "测试模型", value: "fixture::image" }] },
        { key: "prompt", label: "提示词", type: "textarea" },
        { key: "size", label: "尺寸", type: "string" },
    ],
}];

beforeAll(async () => {
    const build = await Bun.build({
        entrypoints: [import.meta.dir + "/fixtures/team-canvas-workflow-harness.tsx"],
        target: "browser", format: "esm",
        define: {
            "import.meta.env.DEV": "false", "import.meta.env.PROD": "true", "import.meta.env.MODE": '"production"',
            "import.meta.env.VITE_CANVAS_LOCAL_MODE": '"true"', "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"',
            "process.env.NODE_ENV": '"production"',
        },
        plugins: [unusedFFmpegAssetUrls, { name: "alias", setup(builder) {
            builder.onResolve({ filter: /^@\// }, args => ({ path: Bun.resolveSync("../src/" + args.path.slice(2), import.meta.dir) }));
        } }],
    });
    if (!build.success) throw new Error(build.logs.join("\n"));
    const script = await build.outputs.find(output => output.path.endsWith(".js"))!.text();
    const cssBuild = await buildCss({ configFile: false, envDir: false, root: import.meta.dir + "/..", logLevel: "error", build: { write: false, rollupOptions: { input: import.meta.dir + "/../src/styles/globals.css" } } });
    if (Array.isArray(cssBuild) || !("output" in cssBuild)) throw new Error("无法构建隔离样式");
    const css = cssBuild.output.filter(output => output.type === "asset" && output.fileName.endsWith(".css")).map(output => output.source).join("\n")
        + await Bun.file(import.meta.dir + "/../src/styles/workspace-product.css").text()
        + ((await build.outputs.find(output => output.path.endsWith(".css"))?.text()) || "");
    server = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(request) {
        const path = new URL(request.url).pathname;
        if (path === "/app.js") return new Response(script, { headers: { "Content-Type": "text/javascript" } });
        if (path === "/app.css") return new Response(css, { headers: { "Content-Type": "text/css" } });
        if (!path.startsWith("/api/")) return new Response('<!doctype html><html><head><meta charset="utf-8"><link rel="stylesheet" href="/app.css"></head><body><div id="root"></div><script type="module" src="/app.js"></script></body></html>', { headers: { "Content-Type": "text/html" } });
        if (scope) return paged(request, path);
        requests.push(`${request.method} ${path}`);
        if (!path.startsWith("/api/team/") || request.headers.get("authorization") !== "Bearer fixture-session") return Response.json({ code: 403, msg: "unexpected route" }, { status: 403 });
        let data: unknown;
        if (path === "/api/team/canvas-workflow-operations") data = { operations };
        else if (path === "/api/team/canvas-workflows" && request.method === "GET") data = { workflows: workflow ? [workflow] : [] };
        else if (path === "/api/team/canvas-workflows/validate" && request.method === "POST") {
            const body = await request.json() as { definition: unknown };
            data = { valid: true, definition: body.definition };
        } else if (path === "/api/team/canvas-workflows" && request.method === "POST") {
            const body = await request.json() as Record<string, unknown>;
            workflow = { ...body, id: "fixture-workflow", revision: 1, createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z" };
            data = workflow;
        } else if (path === "/api/team/canvas-workflows/fixture-workflow/editor" && request.method === "GET") data = { workflow, operations };
        else if (path === "/api/team/canvas-workflows/fixture-workflow" && request.method === "PUT") {
            const body = await request.json() as Record<string, unknown>;
            if (body.expectedRevision !== 1) return Response.json({ code: 409, msg: "版本冲突" }, { status: 409 });
            workflow = { ...workflow, ...body, revision: 2 };
            data = workflow;
        } else if (path === "/api/team/canvas-workflows/fixture-workflow" && request.method === "DELETE") {
            workflow = undefined;
            data = { id: "fixture-workflow" };
        } else return Response.json({ code: 404, msg: "unexpected fixture route" }, { status: 404 });
        return Response.json({ code: 0, data, msg: "ok" });
    } });
}, 120_000);

afterAll(() => { server?.stop(true); });

test("team editor creates, edits and deletes a template through team routes", async () => {
    const child = Bun.spawn(["node", import.meta.dir + "/fixtures/team-canvas-workflows-browser-driver.mjs", server.url.toString()], { stdout: "pipe", stderr: "pipe" });
    const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    if (code !== 0) throw new Error(`隔离浏览器测试失败：${stdout}\n${stderr}`);
    expect(requests).toContain("POST /api/team/canvas-workflows/validate");
    expect(requests).toContain("POST /api/team/canvas-workflows");
    expect(requests).toContain("GET /api/team/canvas-workflows/fixture-workflow/editor");
    expect(requests).toContain("PUT /api/team/canvas-workflows/fixture-workflow");
    expect(requests).toContain("DELETE /api/team/canvas-workflows/fixture-workflow");
    expect(requests.every(path => path.includes(" /api/team/"))).toBe(true);
}, 60_000);

for (const target of ["personal", "team"] as const) {
    test(`${target} workflow library opens and adds the earliest of 501 templates`, async () => {
        scope = target;
        changed = false;
        pages.length = 0;
        try {
            const child = Bun.spawn(["node", import.meta.dir + "/fixtures/team-canvas-workflows-browser-driver.mjs", server.url.toString(), target], { stdout: "pipe", stderr: "pipe" });
            const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
            if (code !== 0) throw new Error(`隔离工作流分页测试失败：${stdout}\n${stderr}`);
            expect(pages).toEqual([...(target === "team" ? [0, 100] : []), 0, 100, 200, 300, 400, 500, 0, 100]);
        } finally {
            scope = undefined;
        }
    }, 90_000);
}
