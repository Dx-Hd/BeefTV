import { useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import { Canvas } from "@react-three/fiber";
import { App } from "antd";
import { CachedResourceImage, CanvasResourceImage } from "@/components/cached-resource-image";
import { CanvasFolderPreview } from "@/components/canvas/canvas-folder-preview";
import { CanvasAngleScene } from "@/components/canvas/canvas-angle-scene";
import { CanvasConfigComposer } from "@/components/canvas/canvas-config-composer";
import type { NodeGenerationInput } from "@/components/canvas/canvas-node-generation";
import { CanvasFolderBrowserModal, CanvasFolderNodePreview } from "@/components/canvas/canvas-folder-browser-modal";
import { CanvasCharacterReferenceNodeContent } from "@/components/canvas/canvas-character-reference-node";
import { CanvasNodeSearchModal } from "@/components/canvas/canvas-node-search-modal";
import { CanvasVersionCompareModal } from "@/components/canvas/canvas-version-compare-modal";
import { StoryboardAssetsCell } from "@/components/canvas/storyboard-assets-cell";
import { CanvasNodeActionContext } from "@/components/canvas/canvas-node-action-context";
import { CanvasNodeGraphContext } from "@/components/canvas/canvas-node-graph-context";
import { CompareNodeContent } from "@/components/canvas/nodes/compare-node";
import { ColorGradeNodeContent } from "@/components/canvas/nodes/color-grade-node";
import { PanoramaNodeContent } from "@/components/canvas/nodes/panorama-node";
import { MediaConversionNodeContent } from "@/components/canvas/nodes/media-conversion-node";
import { ArtCritiqueNodeContent } from "@/components/canvas/nodes/ai-art-critique-node";
import { CanvasDirectorNodePanel } from "@/components/canvas/director/canvas-director-node-panel";
import { DirectorBillboard } from "@/components/canvas/director/director-billboard";
import { DirectorViewport } from "@/components/canvas/director/director-viewport";
import { createDirectorBillboard, createDirectorModel, createDirectorScene } from "@/lib/canvas/director/director-scene";
import { DirectorScreenshotGallery, PanoramaHistoryThumbnail } from "@/components/canvas/director/director-screenshot-gallery";
import { canvasThemes } from "@/lib/canvas-theme";
import { useNodeResourceUrl } from "@/components/canvas/use-node-resource-url";
import { createInlinePreview, syncInlineMentionPreviews } from "@/components/canvas/canvas-mention-editable-dom";
import { CanvasNodeType, type CanvasNodeData } from "@/types/canvas";
import { useResolvedCanvasResourceReferences } from "@/components/canvas/use-resolved-canvas-resource-references";
import { playbackVariantUrl, resourceFileUrl, resolveResourceUrl } from "@/services/api/resources";
import { endTeamCanvasSession, getTeamCanvasSession, isTeamCanvasContext, startTeamCanvasSession } from "@/services/team-canvas-session";
import { setWorkspaceStorageScope } from "@/lib/user-scope";
import { resolveImageUrl } from "@/services/image-storage";
import { resolveMediaUrl } from "@/services/file-storage";
import "./team-resource-hot-probe";

const root = createRoot(document.getElementById("root")!);
const auth = { session: "synthetic-session", member: { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", active: true, role: "editor" as const } };

function ReferenceImage({ src, storageKey }: { src: string; storageKey?: string }) {
    const references = useMemo(() => [{ id: "reference", nodeId: "image", kind: "image" as const, label: "参考图", title: "参考图", active: true, previewUrl: src, storageKey }], [src, storageKey]);
    const [reference] = useResolvedCanvasResourceReferences(references);
    return <img data-test="reference" src={reference.previewUrl || undefined} />;
}

function fixtureNode(id: string, type: CanvasNodeData["type"], content: string, storageKey?: string, poster?: string): CanvasNodeData {
    return { id, type, title: id, position: { x: 0, y: 0 }, width: 200, height: 150, metadata: { content, storageKey, ...(poster ? { videoPreview: { content: poster } } : {}) } } as CanvasNodeData;
}

function NodeImage({ node }: { node: CanvasNodeData }) {
    const { url } = useNodeResourceUrl(node, true);
    return <img data-test="node-image" src={url || undefined} />;
}

function FixtureFolderBrowser({ suffix }: { suffix: string }) {
    const folder = fixtureNode("folder", CanvasNodeType.Frame, "");
    const image = fixtureNode(`image-${suffix}`, CanvasNodeType.Image, `/api/resources/image-${suffix}/file`);
    const video = fixtureNode(`video-${suffix}`, CanvasNodeType.Video, `/api/resources/video-${suffix}/file`, undefined, `/api/resources/poster-${suffix}/file`);
    const audio = fixtureNode(`audio-${suffix}`, CanvasNodeType.Audio, `/api/resources/audio-${suffix}/file`);
    return <App><CanvasFolderBrowserModal folder={folder} childNodes={[image, video, audio]} readOnly onClose={() => {}} onRenameNode={() => {}} onOpenNode={() => {}} onExtractNode={() => {}} onUnpackFolder={() => {}} onDeleteNode={() => {}} /></App>;
}

let conversionNode: CanvasNodeData | undefined;

function FixtureDirectorModel({ url }: { url: string }) {
    const [ready, setReady] = useState(false);
    const scene = useMemo(() => ({ ...createDirectorScene(), objects: [createDirectorModel({ name: "测试模型", url })] }), [url]);
    return <section data-test="director-model" style={{ width: 480, height: 360 }}>
        <DirectorViewport scene={scene} selectedObjectId={null} selectedBone={null} transformMode="translate" renderMode="beauty" playhead={0} playing={false} onSelectObject={() => {}} onSelectBone={() => {}} onObjectTransform={() => {}} onSelectCamera={() => {}} onCameraTransform={() => {}} onMultiObjectTransform={() => {}} onBoneTransform={() => {}} onActorRigReady={() => setReady(true)} />
        <output data-test="director-model-ready">{ready ? "ready" : "waiting"}</output>
    </section>;
}

function ExtendedNodes({ suffix }: { suffix: string }) {
    const image = fixtureNode("source-a", CanvasNodeType.Image, `/api/resources/extended-a-${suffix}/file`);
    const second = fixtureNode("source-b", CanvasNodeType.Image, `/api/resources/extended-b-${suffix}/file`);
    const [conversion, setConversion] = useState<CanvasNodeData>(() => ({ ...fixtureNode("conversion", CanvasNodeType.MediaConversion, ""), metadata: { mediaConversion: { schemaVersion: 1, operation: "grayscale", status: "idle" } } }));
    conversionNode = conversion;
    const theme = canvasThemes.light;
    return <CanvasNodeGraphContext.Provider value={{ getUpstreamNodes: (id) => id === "compare-node" ? [image, second] : [image] }}>
        <CanvasNodeActionContext.Provider value={{ updateNode: (_id, update) => setConversion(update) }}>
            <section data-test="extended-compare" style={{ width: 240, height: 180 }}><CompareNodeContent node={fixtureNode("compare-node", CanvasNodeType.Compare, "")} theme={theme} /></section>
            <section data-test="extended-color" style={{ width: 240, height: 180 }}><ColorGradeNodeContent node={fixtureNode("color", CanvasNodeType.ColorGrade, "")} theme={theme} /></section>
            <section data-test="extended-panorama" style={{ width: 240, height: 180 }}><PanoramaNodeContent node={fixtureNode("panorama", CanvasNodeType.Panorama, "")} theme={theme} /></section>
            <section data-test="extended-critique" style={{ width: 240, height: 180 }}><ArtCritiqueNodeContent node={fixtureNode("critique", CanvasNodeType.Image, "")} /></section>
            <section data-test="extended-conversion" style={{ width: 320, height: 320 }}><MediaConversionNodeContent node={conversion} theme={theme} /></section>
            <section data-test="extended-director" style={{ width: 240, height: 180 }}><CanvasDirectorNodePanel node={{ ...fixtureNode("导演", CanvasNodeType.Image, ""), metadata: { directorCoverUrl: `/api/resources/director-${suffix}/file` } }} scene={null} readNodeContent={() => undefined} onOpen={() => {}} /></section>
            <section data-test="extended-screenshots" style={{ width: 240, height: 180 }}><DirectorScreenshotGallery screenshots={[{ id: "shot", name: "镜头截图", storageKey: "", url: `/api/resources/screenshot-${suffix}/file`, width: 1, height: 1, createdAt: "" }]} /></section>
            <section data-test="extended-history" style={{ width: 240, height: 180 }}><PanoramaHistoryThumbnail fallback={`/api/resources/history-${suffix}/file`} /></section>
            <section data-test="extended-billboard" style={{ width: 240, height: 180 }}><Canvas gl={{ preserveDrawingBuffer: true }} camera={{ position: [0, 0, 3] }}><color attach="background" args={["#000000"]} /><DirectorBillboard object={createDirectorBillboard("测试立牌", `/api/resources/billboard-${suffix}/file`)} selected={false} /></Canvas></section>
        </CanvasNodeActionContext.Provider>
    </CanvasNodeGraphContext.Provider>;
}

Object.assign(window, {
    resourceFixture: {
        context: isTeamCanvasContext,
        urls: (id: string, fallback: string) => ({ generated: resourceFileUrl(id), fallback: resolveResourceUrl(undefined, fallback), keyed: resolveResourceUrl(`resource:${id}`), playback: playbackVariantUrl(id) }),
        start: (token = auth.session) => {
            const session = startTeamCanvasSession({ ...auth, session: token }, "canvas");
            setWorkspaceStorageScope(session.scope, { persist: false });
            return session;
        },
        end: () => { const session = getTeamCanvasSession(); if (session) endTeamCanvasSession(session); },
        reference: (src: string, storageKey?: string) => root.render(<ReferenceImage src={src} storageKey={storageKey} />),
        folder: (src: string) => {
            const folder = { id: "folder", type: CanvasNodeType.Frame, title: "测试文件夹", position: { x: 0, y: 0 }, width: 300, height: 300, metadata: { folder: { style: "stacked" } } } as CanvasNodeData;
            const image = { id: "folder-image", type: CanvasNodeType.Image, title: "测试图片", position: { x: 0, y: 0 }, width: 100, height: 100, metadata: { content: src, storageKey: "resource:folder-image" } } as CanvasNodeData;
            root.render(<CanvasFolderPreview data={folder} childNodes={[image]} active={false} isDropTarget={false} readOnly canOpen={false} onToggleCollapsed={() => {}} onTitleChange={() => {}} onStyleChange={() => {}} onThemeChange={() => {}} />);
        },
        cached: (src: string, storageKey?: string) => root.render(<CachedResourceImage src={src} storageKey={storageKey} eager alt="素材" fallback={<span data-test="unavailable">暂不可用</span>} />),
        canvasImage: (src: string, storageKey?: string) => root.render(<CanvasResourceImage src={src} storageKey={storageKey} eager alt="画布素材" fallback={<span data-test="unavailable">暂不可用</span>} />),
        nodeImage: (src: string, storageKey?: string) => root.render(<NodeImage node={fixtureNode("node-image", CanvasNodeType.Image, src, storageKey)} />),
        extended: (suffix: string) => root.render(<ExtendedNodes key={suffix} suffix={suffix} />),
        directorModel: (url: string) => root.render(<FixtureDirectorModel key={url} url={url} />),
        conversion: () => conversionNode,
        angle: (src: string) => root.render(<CanvasAngleScene mode="camera" rotate={0} tilt={0} distance={4} imageSrc={src} faceLabels={{ back: "后", right: "右", left: "左", top: "上", bottom: "下" }} dirLabels={{ up: "上", down: "下", left: "左", right: "右" }} onRotateChange={() => {}} onTiltChange={() => {}} />),
        composer: (src: string) => {
            const input = { nodeId: "config-image", type: "image", title: "配置图片", image: { id: "image", name: "配置图片", type: "image/png", dataUrl: src } } as NodeGenerationInput;
            root.render(<CanvasConfigComposer value="@[node:config-image]" inputs={[input]} onChange={() => {}} onClose={() => {}} />);
        },
        folderBrowser: (suffix: string) => root.render(<FixtureFolderBrowser suffix={suffix} />),
        linkedPreview: (type: CanvasNodeData["type"], suffix: string) => root.render(<section data-test="linked-preview"><CanvasFolderNodePreview node={fixtureNode(`linked-${type}`, type, `/api/resources/linked-${type}-${suffix}/file`)} /></section>),
        character: (src: string) => root.render(<CanvasCharacterReferenceNodeContent node={{ ...fixtureNode("character", CanvasNodeType.Image, ""), metadata: { characterCoverUrl: src } }} />),
        search: (src: string) => root.render(<CanvasNodeSearchModal open nodes={[fixtureNode("搜索图片", CanvasNodeType.Image, src)]} onClose={() => {}} onFocus={() => {}} />),
        compare: (src: string) => root.render(<CanvasVersionCompareModal open versions={[fixtureNode("版本图片", CanvasNodeType.Image, src)]} onClose={() => {}} onSetPrimary={() => {}} onFocus={() => {}} />),
        storyboard: (type: CanvasNodeData["type"], src: string, poster?: string) => {
            const node = fixtureNode("分镜素材", type, src, undefined, poster);
            root.render(<StoryboardAssetsCell bindings={[{ nodeId: node.id, role: "prop", priority: 1 }]} nodes={[node]} />);
        },
        inline: (src: string) => {
            const reference = { id: "inline", nodeId: "inline", kind: "image" as const, label: "图片", title: "图片", active: true, previewUrl: src };
            const chip = document.createElement("span");
            chip.dataset.mentionReferenceId = reference.id;
            chip.append(createInlinePreview(reference));
            document.body.append(chip);
            syncInlineMentionPreviews(document.body, [reference]);
            return chip.querySelector(".canvas-resource-inline-preview")?.outerHTML;
        },
        resolveImage: (storageKey: string, fallback: string) => resolveImageUrl(storageKey, fallback, { cacheMiss: true }).catch(() => ""),
        resolveMedia: (storageKey: string, fallback: string) => resolveMediaUrl(storageKey || undefined, fallback).catch(() => ""),
        freshUrls: async (id: string) => { const modulePath = `/src/services/api/resources.ts?t=${Date.now()}`; const latest = await import(/* @vite-ignore */ modulePath); return latest.resourceFileUrl(id); },
        clear: () => root.render(null),
        image: (url: string) => { const image = document.createElement("img"); image.dataset.test = "direct"; image.src = url; document.body.append(image); },
    },
});
