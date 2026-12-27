// 由 Rust 的 media::edges 跨层测试启动。只替换浏览器的本地意图存储与 React 状态。
import "../helpers/localforage-bun-memory";
import assert from "node:assert/strict";
import { createCanvasNode, createStoryboardRow } from "@/lib/canvas/canvas-project-domain";
import { reconcileStoryboardTargetConnections, storyboardRowReferenceNodeIds } from "@/lib/canvas/canvas-storyboard-materializer";
import { executeTeamStoryboardBatch } from "@/pages/canvas/team-canvas-generation-executor";
import { prepareTeamBatchTableTargets } from "@/pages/canvas/use-canvas-batch-table";
import { apiClient, configureApiRuntime } from "@/services/api/request";
import {
    assignTeamCanvasProject, createTeamCanvas, createTeamProject, quoteTeamGeneration, quoteTeamGenerationBatch, submitTeamGeneration, submitTeamGenerationBatch,
    teamCanvas, teamGenerationCapabilities, teamGenerationStatusByTask, teamMemberMe,
    type TeamGenerationCharge, type TeamGenerationQuote,
} from "@/services/api/team-member";
import { teamProjectCharacters } from "@/services/api/team-project-characters";
import { createTeamCanvasGenerationCoordinator } from "@/services/team-canvas-generation";
import { loadTeamCanvasCatalog, teamCanvasCatalog } from "@/services/team-canvas-models";
import { commitTeamCanvasProject, readTeamCanvasProject } from "@/services/team-canvas-repository";
import { endTeamCanvasSession, requireCurrentTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import { teamCanvasModelConfig } from "@/stores/use-config-store";
import { CanvasNodeType, type CanvasConnection } from "@/types/canvas";

async function exercise(origin: string, token: string) {
    assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/);
    assert(token);
    configureApiRuntime(`${origin}/api`);
    apiClient.defaults.proxy = false;
    apiClient.defaults.maxRedirects = 0;
    const canvasId = "from-web";
    const session = startTeamCanvasSession({ session: token, member: await teamMemberMe(token) }, canvasId);
    try {
        await createTeamCanvas(token, canvasId, "前端分镜和创作表");
        const workspace = await createTeamProject(token, "场景与角色");
        await assignTeamCanvasProject(token, canvasId, workspace.id, 1);
        const cards = teamProjectCharacters(session, workspace.id);
        const actor = await cards.create({ name: "小雨", definition: { appearance: "短发" } });
        await cards.replaceImages(actor.asset.id, actor.character.versionId, [{ role: "primary", resourceId: "portrait" }]);
        const role = createCanvasNode(CanvasNodeType.Text, { x: 0, y: 250 }, {
            workflowKind: "character", characterAssetId: actor.asset.id, characterVersionPolicy: "current",
        });
        role.id = "role";
        let project = await readTeamCanvasProject(session, canvasId);
        await loadTeamCanvasCatalog(session);
        const catalog = teamCanvasCatalog(session);
        assert.equal(catalog.status, "ready");
        const config = teamCanvasModelConfig(catalog);
        const imageModel = "beeftv::draw";
        const scene = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, { storageKey: "resource:source", content: "blob:preview", status: "success" });
        scene.id = "scene";
        const shots = ["空镜", "带场景", "人物和场景"].map((prompt, i) => {
            const node = createCanvasNode(CanvasNodeType.Image, { x: 400, y: 250 * i }, { model: imageModel, prompt, composerContent: prompt });
            node.id = `still-${i}`;
            return node;
        });
        const rows = shots.map((node, i) => createStoryboardRow(i + 1, {
            id: `r${i}`, imageNodeId: node.id, imageGenerationPrompt: node.metadata?.prompt,
            assetBindings: i ? [
                ...(i === 2 ? [{ nodeId: role.id, role: "character" as const, priority: 100 }] : []),
                { nodeId: scene.id, role: "environment", priority: 90 },
            ] : [],
        }));
        const script = createCanvasNode(CanvasNodeType.Script, { x: 0, y: 500 }, {
            storyboard: { rows, visibleColumns: ["shotNumber", "assets"], referenceNodeIds: [] },
        });
        const table = createCanvasNode(CanvasNodeType.BatchTable, { x: 0, y: 1000 }, {
            batchTable: { operation: "creative", concurrency: 2, rows: [{ id: "table-row", enabled: true, inputNodeIds: [scene.id], prompt: "批量场景" }] },
        });
        const nodesRef = { current: [script, scene, role, ...shots, table] };
        // 手动绑定行或生成动作板只设置 row: 端口，重新整理分镜时会保留这条原线。
        const original: CanvasConnection = { id: "manual", fromNodeId: script.id, toNodeId: shots[0].id, fromHandleId: `row:${rows[0].id}` };
        const connectionsRef = { current: [original] };
        const signal = new AbortController().signal;
        const intents = new Map<string, unknown>();
        let charges: TeamGenerationCharge[] = [];
        const coordinator = createTeamCanvasGenerationCoordinator({
            read: async key => intents.get(key),
            write: async (key, value) => { intents.set(key, structuredClone(value)); },
            remove: async key => { intents.delete(key); },
            check: requireCurrentTeamCanvasSession,
            createId: () => "web-edges",
            quote: quoteTeamGeneration,
            quoteBatch: quoteTeamGenerationBatch,
            submit: submitTeamGeneration,
            submitBatch: async (id, request) => {
                const result = await submitTeamGenerationBatch(id, request);
                assert.equal(result.replayed, false);
                const replay = await submitTeamGenerationBatch(id, request);
                assert.equal(replay.replayed, true);
                assert.deepEqual(replay.charges.map(c => c.taskId), result.charges.map(c => c.taskId));
                return result;
            },
            canvas: teamCanvas,
        });
        const run = await executeTeamStoryboardBatch({
            session, config, nodesRef, connectionsRef, signal, mode: "image", setNodes() {}, setConnections() {},
            async prepareTargets() {
                for (const row of rows) {
                    const ids = storyboardRowReferenceNodeIds(script, row, nodesRef.current, connectionsRef.current, false, row.imageNodeId);
                    connectionsRef.current = reconcileStoryboardTargetConnections(connectionsRef.current, script, row, row.imageNodeId!, ids);
                }
                const batch = await prepareTeamBatchTableTargets({ session, nodeId: table.id, imageModel, nodesRef, connectionsRef, signal });
                nodesRef.current = batch.nodes;
                connectionsRef.current = batch.connections;
                return [...shots.map(node => node.id), ...batch.targetIds];
            },
            async confirm(quote) {
                assert.equal(quote.totalPoints, 30);
                assert.equal(quote.totalTasks, 4);
                const refs = quote.items.map(item => (item.quote as TeamGenerationQuote).referenceNodeIds || []);
                assert.deepEqual(refs, [[], [scene.id], [scene.id, role.id], [scene.id]]);
                console.log("Web quote", quote.totalPoints, JSON.stringify(refs));
                return true;
            },
        }, {
            generate: coordinator.generateBatch,
            capabilities: teamGenerationCapabilities,
            async persist(id, patch) {
                await commitTeamCanvasProject(session, { ...project, ...patch }, project.revision!);
                project = await readTeamCanvasProject(session, id);
                assert.deepEqual(project.connections, connectionsRef.current);
                assert.equal(project.nodes.find(node => node.id === scene.id)?.metadata?.content, `${origin}/api/team/resources/source/file`);
                assert.deepEqual(project.connections.find(edge => edge.id === original.id), original);
                const relations = project.connections.map(edge => edge.relation || edge.fromHandleId || "media");
                assert.deepEqual(relations.sort(), ["batch-output", "media", "media", "media", "row:r0", "storyboard-asset-reference", "storyboard-output", "storyboard-output"]);
                console.log("Web saved", project.revision, relations.join(","));
            },
            project: () => project,
            async sync(_session, received) { charges = received; },
        });
        assert.equal(run.submitted, true);
        assert.equal(intents.size, 0);
        assert.equal(charges.length, 4);
        for (const charge of charges) {
            for (let i = 0; i < 100; i++) {
                const current = await teamGenerationStatusByTask(token, charge.taskId);
                if (current.taskStatus === "succeeded" && current.charge.status === "settled") break;
                assert.notEqual(current.taskStatus, "failed", current.error || current.errorCode);
                assert.ok(i < 99, "任务未结算");
                await Bun.sleep(100);
            }
        }
        const result = await teamCanvas(token, canvasId);
        assert.deepEqual(result.connections, project.connections);
        assert.deepEqual(result.nodes?.map(node => node.id), project.nodes.map(node => node.id));
        for (const charge of charges) {
            const meta = result.nodes?.find(node => node.id === charge.nodeId)?.metadata;
            assert.equal(meta?.taskId, charge.taskId);
            assert.match(meta?.storageKey || "", /^resource:.+/);
        }
        console.log("Web verified", charges.length, "settled results and unchanged connections");
    } finally {
        endTeamCanvasSession(session);
    }
}

try {
    await exercise(process.env.BEEFTV_EDGE_TEST_ORIGIN || "", process.env.BEEFTV_EDGE_TEST_SESSION || "");
} catch (error) {
    // HTTP 客户端异常的完整对象可能带有本轮临时会话头。
    console.error(error instanceof Error ? error.message : "跨层测试失败");
    process.exitCode = 1;
}
