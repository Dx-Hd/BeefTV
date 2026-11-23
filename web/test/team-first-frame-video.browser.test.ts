import { expect, test } from "bun:test";
import { randomUUID } from "node:crypto";
import { mkdtemp, rm, rmdir, symlink } from "node:fs/promises";
import { createServer as createNetServer } from "node:net";
import { join, resolve } from "node:path";
import react from "@vitejs/plugin-react";
import { createServer } from "vite";

test("团队首帧视频在真实画布和临时托管服务确认并恢复原操作", async () => {
    const directory = await mkdtemp(join(resolve(import.meta.dir, "../../..", ".beeftv-isolated-tests"), "first-frame-"));
    const alias = resolve(import.meta.dir, "../../../..", `first-frame-temp-${randomUUID()}`);
    const previousTemp = { TEMP: process.env.TEMP, TMP: process.env.TMP, TMPDIR: process.env.TMPDIR };
    let aliasCreated = false;
    try {
    await symlink(directory, alias, "junction");
    aliasCreated = true;
    process.env.TEMP = process.env.TMP = process.env.TMPDIR = alias;
    const webRoot = resolve(import.meta.dir, "..");
    const probe = createNetServer();
    await new Promise<void>((resolve, reject) => { probe.once("error", reject); probe.listen(0, "127.0.0.1", resolve); });
    const address = probe.address();
    if (!address || typeof address === "string") throw new Error("无法选择隔离前端端口");
    const port = address.port;
    await new Promise<void>((resolve, reject) => probe.close((error) => error ? reject(error) : resolve()));
    const vite = await createServer({
        configFile: false, envFile: false, envPrefix: "FIRST_FRAME_FIXTURE_", root: webRoot, publicDir: false, cacheDir: join(alias, "vite-cache"),
        plugins: [{
            name: "first-frame-live-draft-fixture",
            enforce: "pre",
            transform(source, id) {
                if (!id.replaceAll("\\", "/").endsWith("/src/pages/canvas/project.tsx")) return;
                const marker = "    const projectMenu = useCanvasProjectMenu({";
                if (!source.includes(marker)) throw new Error("未找到首帧浏览器实时草稿入口");
                return source.replace(marker, `    Object.assign(window, {
        firstFrameReadLive: readLiveCanvasContent,
        firstFrameEditLive: () => {
            const chat = chatSessionsRef.current.map((item) => ({ ...item, id: "chat-manual", title: "手动核对的聊天草稿" }));
            chatSessionsRef.current = chat;
            activeChatIdRef.current = "chat-manual";
            setChatSessions(chat);
            setActiveChatId("chat-manual");
            const nodes = nodesRef.current.map((node) => node.id === "script" ? { ...node, title: "手动核对的节点草稿" } : node);
            nodesRef.current = nodes;
            setNodes(nodes);
            const connections = [...connectionsRef.current, { id: "manual-draft-edge", fromNodeId: "frame-b", toNodeId: "script" }];
            connectionsRef.current = connections;
            setConnections(connections);
        },
    });
${marker}`);
            },
        }, react()], resolve: { alias: { "@": resolve(webRoot, "src") } },
        define: { __APP_VERSION__: '"fixture"', __BEEFTV_HEAVY_MEDIA_ENABLED__: "false", "import.meta.env.VITE_CANVAS_BACKEND_URL": '"/api"' },
        server: { host: "127.0.0.1", port, strictPort: true, hmr: false }, logLevel: "error",
    });
    try {
        await vite.listen();
        const bound = vite.httpServer?.address();
        if (!bound || typeof bound === "string") throw new Error("隔离前端服务未监听回环地址");
        const uiOrigin = `http://127.0.0.1:${bound.port}`;
        const child = Bun.spawn(["go", "test", "./internal/handler", "-run", process.env.FIRST_FRAME_GO_TEST || "^TestTeamFirstFrameVideoBrowser$", "-count=1", "-v"], {
            cwd: resolve(import.meta.dir, "../../backend"),
            env: { PATH: process.env.PATH || "", SystemRoot: process.env.SystemRoot || "", USERPROFILE: process.env.USERPROFILE || "", LOCALAPPDATA: process.env.LOCALAPPDATA || "", APPDATA: process.env.APPDATA || "", TEMP: alias, TMP: alias, TMPDIR: alias, GOCACHE: process.env.FIRST_FRAME_GO_CACHE || join(alias, "go-cache"), FIRST_FRAME_PHYSICAL_TMP: directory, TEAM_FIRST_FRAME_UI_VITE: uiOrigin, GIN_MODE: "release", GOPROXY: "off", GOSUMDB: "off", GOTOOLCHAIN: "local" },
            stdout: "pipe", stderr: "pipe",
        });
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        if (code !== 0) throw new Error(`隔离首帧浏览器测试失败：\n${stdout}\n${stderr}`);
        expect(stdout).toContain("PASS: TestTeamFirstFrameVideoBrowser");
    } finally {
        await vite.close();
    }
    } finally {
        for (const [key, value] of Object.entries(previousTemp)) {
            if (value === undefined) delete process.env[key];
            else process.env[key] = value;
        }
        if (aliasCreated) await rmdir(alias);
        await rm(directory, { recursive: true, force: true });
    }
}, 600_000);
