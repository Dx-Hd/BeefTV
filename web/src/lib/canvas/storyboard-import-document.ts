import { NODE_DEFAULT_SIZE } from "@/constant/canvas";
import { layoutGridSplitCells } from "@/lib/canvas/canvas-grid-split";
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

function placeImportGrid(nodes: CanvasNodeData[], origin: { x: number; y: number }, columns: number, gap: number) {
    const positions = layoutGridSplitCells(origin, nodes.map(({ width, height }, index) => ({
        row: Math.floor(index / columns), column: index % columns, width, height,
    })), gap);
    let right = origin.x;
    nodes.forEach((node, index) => {
        node.position = positions[index];
        right = Math.max(right, node.position.x + node.width);
    });
    return right;
}

export function buildStoryboardImportDocument(
    id: string,
    title: string,
    parts: StoryboardDocumentPart[],
    settings: StoryboardVideoSettings,
): StoryboardImportDocument {
    const scriptSpec = NODE_DEFAULT_SIZE[CanvasNodeType.Script];
    const script = createCanvasNode(CanvasNodeType.Script, {
        x: 64 + scriptSpec.width / 2, y: 64 + scriptSpec.height / 2,
    });
    script.id = id + "-script";
    script.title = "PART 分镜";
    script.height = storyboardNodeHeight(parts.length);
    const images = new Map<string, CanvasNodeData>();
    const videos: CanvasNodeData[] = [];
    let connections: CanvasConnection[] = [];
    const rows = parts.map((part, index) => {
        const referenceNodes = part.images.map(image => {
            const existing = images.get(image.assetId);
            if (existing) return existing;
            const imageIndex = images.size;
            const node = createCanvasNode(CanvasNodeType.Image, { x: 0, y: 0 }, {
                status: "success", assetId: image.assetId, content: teamResourceFileUrl(image.resourceId, apiBaseURL),
                storageKey: "resource:" + image.resourceId, mimeType: image.mimeType,
                naturalWidth: image.width, naturalHeight: image.height,
            });
            node.id = id + "-image-" + (imageIndex + 1);
            node.title = image.title;
            const sized = image.width && image.height ? { ...node, ...fitNodeSize(image.width, image.height) } : node;
            images.set(image.assetId, sized);
            return sized;
        });
        const video = createCanvasNode(CanvasNodeType.Video, { x: 0, y: 0 }, {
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
    const references = Array.from(images.values());
    const startVideoX = script.position.x + script.width + 128;
    const videoRight = placeImportGrid(videos, { x: startVideoX, y: script.position.y }, 3, 96);
    placeImportGrid(references, { x: videoRight + 100, y: script.position.y }, 4, 60);
    return { id, title, revision: 0, nodes: [script, ...videos, ...references], connections };
}
