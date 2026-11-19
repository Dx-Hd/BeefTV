import assert from "node:assert/strict";
import test, { describe } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type LocalForage from "localforage";

import { CanvasNodeContextMenu } from "@/components/canvas/canvas-context-menu";
import { installLocalForageStoreFactoryForTests, MEDIA_FILES_STORE_NAME } from "@/lib/localforage-storage";
import { deleteLocalMedia } from "@/services/local-media-repository";
import {
    batchDownloadCanvasMediaNodes,
    buildBatchDownloadFilename,
    collectDownloadableMediaNodes,
} from "./canvas-batch-download";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

function makeNode(overrides: Partial<CanvasNodeData> & { id: string; type: CanvasNodeData["type"] }): CanvasNodeData {
    return {
        title: overrides.id,
        position: { x: 0, y: 0 },
        width: 320,
        height: 180,
        ...overrides,
    };
}

describe("canvas-batch-download", () => {
    test("collectDownloadableMediaNodes filters non-media or empty nodes and sorts in storyboard order", () => {
        const nodes: CanvasNodeData[] = [
            makeNode({
                id: "shot-row2-right",
                type: CanvasNodeType.Video,
                title: "镜头4",
                position: { x: 600, y: 400 },
                metadata: { content: "https://example.com/4.mp4" },
            }),
            makeNode({
                id: "shot-row1-right",
                type: CanvasNodeType.Image,
                title: "镜头2",
                position: { x: 500, y: 120 },
                metadata: { content: "https://example.com/2.png" },
            }),
            makeNode({
                id: "shot-row1-left",
                type: CanvasNodeType.Video,
                title: "镜头1",
                position: { x: 100, y: 100 },
                metadata: { content: "https://example.com/1.mp4" },
            }),
            makeNode({
                id: "shot-row2-left",
                type: CanvasNodeType.Audio,
                title: "旁白3",
                position: { x: 120, y: 380 },
                metadata: { content: "https://example.com/3.mp3" },
            }),
            makeNode({
                id: "text-node",
                type: CanvasNodeType.Text,
                title: "文本",
                position: { x: 0, y: 0 },
                metadata: { content: "分镜脚本" },
            }),
            makeNode({
                id: "empty-video",
                type: CanvasNodeType.Video,
                title: "空视频",
                position: { x: 50, y: 50 },
                metadata: { content: "   " },
            }),
        ];

        const selected = collectDownloadableMediaNodes(
            nodes,
            ["shot-row2-right", "shot-row1-right", "shot-row1-left", "shot-row2-left", "text-node", "empty-video"],
        );
        assert.deepEqual(selected.map((n) => n.id), [
            "shot-row1-left",
            "shot-row1-right",
            "shot-row2-left",
            "shot-row2-right",
        ]);
    });

    test("buildBatchDownloadFilename pads index, sanitizes title, and infers extension", () => {
        const videoNode = makeNode({
            id: "v1",
            type: CanvasNodeType.Video,
            title: "镜头1:开场/雨夜?",
            metadata: { content: "https://example.com/shot1.mp4", mimeType: "video/mp4" },
        });
        assert.equal(buildBatchDownloadFilename(videoNode, 0, 8), "01_镜头1_开场_雨夜.mp4");

        const untitledImage = makeNode({
            id: "img2",
            type: CanvasNodeType.Image,
            title: "   ",
            metadata: { content: "https://example.com/frame.webp?token=1" },
        });
        assert.equal(buildBatchDownloadFilename(untitledImage, 1, 8), "02_图片.webp");

        const audioNode = makeNode({
            id: "aud3",
            type: CanvasNodeType.Audio,
            title: "角色对白.wav",
            metadata: { content: "blob:http://localhost/audio-1", mimeType: "audio/wav" },
        });
        assert.equal(buildBatchDownloadFilename(audioNode, 2, 120), "003_角色对白.wav");
    });

    test("batchDownloadCanvasMediaNodes downloads sequentially with fetch or CORS anchor fallback", async () => {
        const nodes: CanvasNodeData[] = [
            makeNode({
                id: "v1",
                type: CanvasNodeType.Video,
                title: "镜头1视频",
                metadata: { content: "https://example.com/1.mp4", mimeType: "video/mp4" },
            }),
            makeNode({
                id: "v2",
                type: CanvasNodeType.Image,
                title: "镜头2分镜",
                metadata: { content: "https://cdn.example.com/2.png", mimeType: "image/png" },
            }),
            makeNode({
                id: "v3",
                type: CanvasNodeType.Video,
                title: "缺失视频",
                metadata: { content: "https://example.com/404.mp4", mimeType: "video/mp4" },
            }),
        ];

        const triggered: Array<{ href: string; filename: string }> = [];
        const result = await batchDownloadCanvasMediaNodes(nodes, {
            staggerMs: 0,
            fetchImpl: (async (input: RequestInfo | URL) => {
                const url = String(input);
                if (url.includes("1.mp4")) {
                    return new Response(new Blob(["video-bytes"], { type: "video/mp4" }), { status: 200 });
                }
                if (url.includes("2.png")) {
                    throw new TypeError("Failed to fetch (CORS)");
                }
                return new Response(null, { status: 404 });
            }) as typeof fetch,
            triggerDownload: (href, filename) => {
                triggered.push({ href, filename });
            },
        });

        assert.deepEqual(result, { downloaded: 2, failed: 1 });
        assert.deepEqual(triggered.map((item) => item.filename), [
            "01_镜头1视频.mp4",
            "02_镜头2分镜.png",
        ]);
        assert.equal(triggered[1]?.href, "https://cdn.example.com/2.png");
    });

    test("downloads locally stored audio after its previous object URL expires", async () => {
        const key = "audio:test:batch-download";
        const audio = new Blob(["local audio"], { type: "audio/wav" });
        installLocalForageStoreFactoryForTests((name) => ({
            ready: async () => undefined,
            getItem: async (itemKey: string) => name === MEDIA_FILES_STORE_NAME && itemKey === key ? audio : null,
            removeItem: async () => undefined,
        }) as unknown as LocalForage);
        const node = makeNode({ id: "local-audio", type: CanvasNodeType.Audio, metadata: { storageKey: key, content: "blob:http://localhost/expired", mimeType: "audio/wav" } });
        let downloadedUrl = "";
        try {
            assert.equal(collectDownloadableMediaNodes([node], [node.id]).length, 1);
            const result = await batchDownloadCanvasMediaNodes([node], { staggerMs: 0, triggerDownload: (url) => { downloadedUrl = url; } });
            assert.deepEqual(result, { downloaded: 1, failed: 0 });
            assert.equal(await (await fetch(downloadedUrl)).text(), "local audio");
            const missing = makeNode({ id: "missing", type: CanvasNodeType.Audio, metadata: { content: "blob:http://localhost/expired" } });
            assert.deepEqual(await batchDownloadCanvasMediaNodes([missing], { staggerMs: 0, triggerDownload: () => { throw new Error("must not download missing blob"); } }), { downloaded: 0, failed: 1 });
        } finally {
            await deleteLocalMedia([key]);
            installLocalForageStoreFactoryForTests();
        }
    });

    test("media menus expose distinct actions and disable unavailable content", () => {
        const noop = () => {};
        const props = {
            menu: { type: "node" as const, x: 100, y: 100, nodeId: "media" },
            canUndo: false, canRedo: false, canPaste: false,
            onClose: noop, onAddNode: noop, onAddFolder: noop, onChooseStyle: noop,
            onOpenDirector: noop, onUpload: noop, onOpenAssets: noop, onOpenProjectCharacters: noop,
            onOpenGenerationHistory: noop, onUndo: noop, onRedo: noop, onPaste: noop,
            onCopyNode: noop, onCreateGenerationCopy: noop, onDuplicate: noop, onDelete: noop,
            onSaveAsset: noop, onDownload: noop, onViewMedia: noop, onEditText: noop,
            onOpenDrawing: noop, onGenerateImage: noop, onCopyContent: noop, onCopyMediaUrl: noop,
            onUploadToArkPrivateAsset: noop, onSetAssetCategory: noop, onToggleFrame: noop,
        };
        const buttons = (node: CanvasNodeData, extra = {}) => {
            const html = renderToStaticMarkup(createElement(CanvasNodeContextMenu, { ...props, ...extra, node }));
            return [...html.matchAll(/<button\b[^>]*>[\s\S]*?<\/button>/g)].map((match) => match[0]);
        };
        const button = (items: string[], label: string) => {
            const found = items.find((item) => item.includes(`>${label}<`));
            assert.ok(found, `missing ${label}`);
            return found;
        };
        const image = makeNode({ id: "media", type: CanvasNodeType.Image, metadata: { content: "https://example.com/a.png" } });
        const imageButtons = buttons(image, { canPaste: true, isProjectLinked: true });
        for (const label of ["下载", "保存到项目资产", "复制节点", "复制图片", "创建副本", "粘贴", "复制图片地址到剪贴板", "删除节点"]) {
            assert.doesNotMatch(button(imageButtons, label), /\sdisabled(?:=|\s|>)/);
        }
        const emptyButtons = buttons({ ...image, metadata: {} });
        for (const label of ["下载", "保存到我的素材", "复制图片", "粘贴", "复制图片地址到剪贴板"]) {
            assert.match(button(emptyButtons, label), /\sdisabled(?:=|\s|>)/);
        }
        assert.doesNotMatch(button(emptyButtons, "创建副本"), /\sdisabled(?:=|\s|>)/);
        const localVideo = buttons(makeNode({ id: "media", type: CanvasNodeType.Video, metadata: { content: "blob:local" } }));
        assert.match(button(localVideo, "复制视频地址到剪贴板"), /\sdisabled(?:=|\s|>)/);
        assert.equal(localVideo.some((item) => item.includes(">复制图片<")), false);
        const storedVideo = buttons(makeNode({ id: "media", type: CanvasNodeType.Video, metadata: { content: "blob:local", storageKey: "resource:123" } }));
        assert.doesNotMatch(button(storedVideo, "复制视频地址到剪贴板"), /\sdisabled(?:=|\s|>)/);
    });

    test("CanvasNodeContextMenu renders batch download action for multi-selection on node and canvas menus", () => {
        const noop = () => {};
        const baseProps = {
            canUndo: false,
            canRedo: false,
            canPaste: false,
            selectedCount: 3,
            downloadableSelectionCount: 2,
            onClose: noop,
            onAddNode: noop,
            onAddFolder: noop,
            onChooseStyle: noop,
            onOpenDirector: noop,
            onUpload: noop,
            onOpenAssets: noop,
            onOpenProjectCharacters: noop,
            onOpenGenerationHistory: noop,
            onUndo: noop,
            onRedo: noop,
            onPaste: noop,
            onCopyNode: noop,
            onCreateGenerationCopy: noop,
            onDuplicate: noop,
            onDelete: noop,
            onSaveAsset: noop,
            onDownload: noop,
            onViewMedia: noop,
            onEditText: noop,
            onOpenDrawing: noop,
            onGenerateImage: noop,
            onCopyContent: noop,
            onCopyMediaUrl: noop,
            onUploadToArkPrivateAsset: noop,
            onSetAssetCategory: noop,
            onToggleFrame: noop,
            onSpreadSelection: noop,
            onCopySelection: noop,
            onDeleteSelection: noop,
            onBatchDownloadSelection: noop,
        };

        const nodeMenuMarkup = renderToStaticMarkup(
            createElement(CanvasNodeContextMenu, {
                ...baseProps,
                menu: { type: "node", x: 100, y: 100, nodeId: "v1" },
            }),
        );
        assert.equal(nodeMenuMarkup.includes("批量下载素材 (2)"), true);

        const canvasMenuMarkup = renderToStaticMarkup(
            createElement(CanvasNodeContextMenu, {
                ...baseProps,
                menu: { type: "canvas", x: 100, y: 100, position: { x: 0, y: 0 } },
            }),
        );
        assert.equal(canvasMenuMarkup.includes("批量下载素材 (2)"), true);
    });
});
