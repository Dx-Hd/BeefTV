import { NODE_DEFAULT_SIZE } from "@/constant/canvas";
import { fitNodeSize } from "@/lib/canvas/canvas-node-size";
import { createCanvasNode, createStoryboardRow } from "@/lib/canvas/canvas-project-domain";
import { bindingForConnectedNode, reconcileStoryboardTargetConnections } from "@/lib/canvas/canvas-storyboard-materializer";
import { storyboardNodeHeight } from "@/lib/canvas/canvas-storyboard-layout";
import { teamResourceFileUrl } from "@/lib/resource-reference";
import { apiBaseURL } from "@/services/api/request";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData } from "@/types/canvas";
import type { StoryboardImportPart } from "./storyboard-import";

export type StoryboardReferenceImage = {
    assetId: string;
    resourceId: string;
    title: string;
    width?: number;
    height?: number;
    mimeType?: string;
};

export type StoryboardVideoSettings = { model: string; size: string; resolution: string };
export type StoryboardDocumentPart = StoryboardImportPart & { images: StoryboardReferenceImage[] };
export type StoryboardImportDocument = {
    id: string;
    title: string;
    revision: 0;
    nodes: CanvasNodeData[];
    connections: CanvasConnection[];
};

export function buildStoryboardImportDocument(
    id: string,
    title: string,
    parts: StoryboardDocumentPart[],
    settings: StoryboardVideoSettings,
): StoryboardImportDocument {
    const imageSpec = NODE_DEFAULT_SIZE[CanvasNodeType.Image];
    const videoSpec = NODE_DEFAULT_SIZE[CanvasNodeType.Video];
    const scriptSpec = NODE_DEFAULT_SIZE[CanvasNodeType.Script];
    const script = createCanvasNode(CanvasNodeType.Script, {
        x: 64 + scriptSpec.width / 2, y: 64 + scriptSpec.height / 2,
    });
    script.id = id + "-script";
    script.title = "PART 分镜";
    script.height = storyboardNodeHeight(parts.length);
    const startVideoX = script.position.x + script.width + 128;
    const images = new Map<string, CanvasNodeData>();
    const videos: CanvasNodeData[] = [];
    let connections: CanvasConnection[] = [];
    const rows = parts.map((part, index) => {
        const referenceNodes = part.images.map(image => {
            const existing = images.get(image.assetId);
            if (existing) return existing;
            const imageIndex = images.size;
            const node = createCanvasNode(CanvasNodeType.Image, {
                x: startVideoX + 3 * (videoSpec.width + 64) + 100 + (imageIndex % 4) * (imageSpec.width + 32) + imageSpec.width / 2,
                y: 64 + Math.floor(imageIndex / 4) * (imageSpec.height + 60) + imageSpec.height / 2,
            }, {
                status: "success", assetId: image.assetId, content: teamResourceFileUrl(image.resourceId, apiBaseURL),
                storageKey: "resource:" + image.resourceId, mimeType: image.mimeType,
                naturalWidth: image.width, naturalHeight: image.height,
            });
            node.id = id + "-image-" + (imageIndex + 1);
            node.title = image.title;
            const size = image.width && image.height ? fitNodeSize(
                image.width, image.height, imageSpec.width, imageSpec.height,
                Math.min(imageSpec.width, imageSpec.height) / 2, Math.min(imageSpec.width, imageSpec.height) / 2,
            ) : null;
            const sized = size ? { ...node, ...size } : node;
            images.set(image.assetId, sized);
            return sized;
        });
        const video = createCanvasNode(CanvasNodeType.Video, {
            x: startVideoX + (index % 3) * (videoSpec.width + 64) + videoSpec.width / 2,
            y: 64 + Math.floor(index / 3) * (videoSpec.height + 100) + videoSpec.height / 2,
        }, {
            model: settings.model || undefined, size: settings.size, vquality: settings.resolution,
            status: "idle", generationMode: "video", workflowKind: "shot",
            seconds: String(part.outputDuration ?? part.duration), shotIndex: index + 1,
            videoEditOperation: referenceNodes.length ? "reference_to_video" : "text_to_video",
            prompt: part.prompt, composerContent: part.prompt,
        });
        video.id = id + "-video-" + (index + 1);
        video.title = part.part + " · " + part.shots.trim();
        videos.push(video);
        const row = createStoryboardRow(index + 1, {
            id: id + "-part-" + (index + 1),
            sourcePart: part.part, sourceShotNumbers: part.shots,
            durationSeconds: part.duration, dialogue: part.dialogue, plotDescription: part.plot, videoMotionPrompt: part.prompt,
            videoNodeId: video.id,
            assetBindings: referenceNodes.flatMap(node => {
                const binding = bindingForConnectedNode(node);
                return binding ? [{ ...binding, priority: 0 }] : [];
            }),
        });
        connections = reconcileStoryboardTargetConnections(connections, script, row, video.id, referenceNodes.map(node => node.id));
        return row;
    });
    script.metadata = {
        ...script.metadata,
        storyboard: { rows, visibleColumns: ["shotNumber", "durationSeconds", "videoMotionPrompt", "dialogue", "assets"], referenceNodeIds: [] },
    };
    return { id, title, revision: 0, nodes: [script, ...videos, ...images.values()], connections };
}
