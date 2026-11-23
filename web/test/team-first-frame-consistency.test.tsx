import { afterEach, describe, expect, it } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";

import { CanvasConfigComposer } from "@/components/canvas/canvas-config-composer";
import { prepareTeamGenerationNode } from "@/pages/canvas/team-canvas-generation-executor";
import { apiClient } from "@/services/api/request";
import { loadTeamCanvasCatalog, teamModelSupportsFirstFrame, teamSelectedVideoSupportsFirstFrame, type TeamCanvasModel } from "@/services/team-canvas-models";
import { endTeamCanvasSession, startTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { useConfigStore } from "@/stores/use-config-store";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";

const noop = () => {};

const newapiModel: TeamCanvasModel = {
    modelKey: "newapi-ch::veo-ref",
    displayName: "Veo Ref",
    capability: "video",
    protocol: "newapi",
    supportsFirstFrame: false,
    videoCapabilitiesVersion: "v1",
    capabilityConfig: {
        version: 1,
        video: {
            references: { promptMaxChars: 8000, minImages: 0, maxImages: 1, maxVideos: 0, maxAudios: 0, maxImageBytes: 0, maxVideoBytes: 0, maxAudioBytes: 0, maxVideoDurationSeconds: 0, maxAudioDurationSeconds: 0 },
            duration: { selection: "range", min: 1, max: 15, step: 1, default: 5 },
            ratios: ["16:9"],
            defaultRatio: "16:9",
            resolutions: ["720p"],
            defaultResolution: "720p",
            generateAudio: { supported: false, default: false },
            watermark: { supported: false, default: false },
            operations: ["text_to_video", "image_to_video"],
            defaultOperation: "text_to_video",
            taskTypeConstraints: true,
        },
    },
};

const beeftvModel: TeamCanvasModel = {
    modelKey: "beeftv::seedance-ff",
    displayName: "Seedance First Frame",
    capability: "video",
    protocol: "newapi",
    supportsFirstFrame: true,
    videoCapabilitiesVersion: "v1",
    capabilityConfig: {
        version: 1,
        video: {
            references: { promptMaxChars: 8000, minImages: 0, maxImages: 2, maxVideos: 0, maxAudios: 0, maxImageBytes: 0, maxVideoBytes: 0, maxAudioBytes: 0, maxVideoDurationSeconds: 0, maxAudioDurationSeconds: 0 },
            duration: { selection: "range", min: 1, max: 15, step: 1, default: 5 },
            ratios: ["16:9"],
            defaultRatio: "16:9",
            resolutions: ["720p"],
            defaultResolution: "720p",
            generateAudio: { supported: false, default: false },
            watermark: { supported: false, default: false },
            operations: ["text_to_video", "image_to_video"],
            defaultOperation: "text_to_video",
            operationFrameRoles: { image_to_video: ["first", "first,last"] },
            taskTypeConstraints: true,
        },
    },
};

let activeSession: TeamCanvasSession | undefined;
const previousAdapter = apiClient.defaults.adapter;

async function startCatalogSession(models: TeamCanvasModel[]): Promise<TeamCanvasSession> {
    apiClient.defaults.adapter = async (request) => {
        const path = request.url || "";
        const data = path === "/team/models"
            ? { models }
            : path === "/team/point-rates"
              ? models.map((item) => ({ modelKey: item.modelKey, resolution: "720p", pointsPerSecond: 10 }))
              : path === "/team/image-point-rates" || path === "/team/audio-point-rates"
                ? []
                : undefined;
        if (!data) throw new Error(`Unexpected route ${path}`);
        return { config: request, data: { code: 0, data }, headers: {}, status: 200, statusText: "OK" };
    };
    const session = startTeamCanvasSession({
        session: "token",
        team: { id: "team-1", name: "团队", role: "editor", ownerWorkspaceId: "owner" },
        member: { id: "member-1", teamId: "team-1", login: "a", displayName: "A", role: "editor", active: true },
    }, "canvas-1");
    activeSession = session;
    await loadTeamCanvasCatalog(session);
    return session;
}

afterEach(() => {
    if (activeSession) {
        endTeamCanvasSession(activeSession);
        activeSession = undefined;
    }
    apiClient.defaults.adapter = previousAdapter;
});

describe("first-frame vs plain-reference video model consistency", () => {
    it("distinguishes supportsFirstFrame across catalog helpers", async () => {
        const session = await startCatalogSession([newapiModel, beeftvModel]);
        expect(teamModelSupportsFirstFrame(newapiModel)).toBe(false);
        expect(teamModelSupportsFirstFrame(beeftvModel)).toBe(true);
        expect(teamSelectedVideoSupportsFirstFrame(session, "newapi-ch::veo-ref")).toBe(false);
        expect(teamSelectedVideoSupportsFirstFrame(session, "beeftv::seedance-ff")).toBe(true);
    });

    it("prepares plain 1-image ref on newapi while rejecting explicit first-frame metadata", async () => {
        const session = await startCatalogSession([newapiModel, beeftvModel]);
        const config = useConfigStore.getState();
        const imgNode: CanvasNodeData = {
            id: "img-1",
            type: CanvasNodeType.Image,
            title: "镜头参考图",
            position: { x: 0, y: 0 },
            width: 300,
            height: 200,
            metadata: { status: "success", storageKey: "resource:r1", content: "/api/team/media/r1" },
        };
        const plainVideo: CanvasNodeData = {
            id: "vid-1",
            type: CanvasNodeType.Video,
            title: "视频",
            position: { x: 400, y: 0 },
            width: 320,
            height: 240,
            metadata: { model: "newapi-ch::veo-ref", prompt: "让@[node:img-1]动起来", seconds: "5", vquality: "720p", size: "16:9" },
        };
        const explicitFirstFrameVideo: CanvasNodeData = {
            ...plainVideo,
            metadata: { ...plainVideo.metadata, videoEditOperation: "image_to_video", videoStartFrameNodeId: "img-1" },
        };
        const connections = [{ id: "e1", fromNodeId: "img-1", toNodeId: "vid-1" }];
        const prepared = prepareTeamGenerationNode({
            session,
            source: plainVideo,
            mode: "video",
            prompt: "让@[node:img-1]动起来",
            config,
            nodes: [imgNode, plainVideo],
            connections,
            previousMayRetry: false,
        });
        expect(prepared.modelKey).toBe("newapi-ch::veo-ref");
        expect(prepared.references.image).toEqual(["img-1"]);
        expect(() =>
            prepareTeamGenerationNode({
                session,
                source: explicitFirstFrameVideo,
                mode: "video",
                prompt: "让@[node:img-1]动起来",
                config,
                nodes: [imgNode, explicitFirstFrameVideo],
                connections,
                previousMayRetry: false,
            }),
        ).toThrow("当前团队模型暂不支持所选视频操作");
    });

    it("hides first-frame mode switch in CanvasConfigComposer when selected team model does not support first frame", async () => {
        await startCatalogSession([newapiModel, beeftvModel]);
        const inputs = [
            { nodeId: "img-1", type: "image" as const, title: "参考分镜图", previewUrl: "/api/team/media/r1" },
        ];
        const newapiHtml = renderToStaticMarkup(
            <CanvasConfigComposer
                model="newapi-ch::veo-ref"
                value="让画面动起来"
                inputs={inputs}
                generationMode="video"
                metadata={{ videoEditOperation: "image_to_video" }}
                onChange={noop}
                onMetadataChange={noop}
                onClose={noop}
            />,
        );
        expect(newapiHtml).not.toContain("首尾帧");
        expect(newapiHtml).not.toContain("全能参考");

        const beeftvHtml = renderToStaticMarkup(
            <CanvasConfigComposer
                model="beeftv::seedance-ff"
                value="让画面动起来"
                inputs={inputs}
                generationMode="video"
                metadata={{ videoEditOperation: "image_to_video" }}
                onChange={noop}
                onMetadataChange={noop}
                onClose={noop}
            />,
        );
        expect(beeftvHtml).toContain("首尾帧");
        expect(beeftvHtml).toContain("全能参考");
    });
});
