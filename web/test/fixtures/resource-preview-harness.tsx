import { createRoot } from "react-dom/client";
import "./canvas-image-preview-harness";
import { AssetMediaPreview } from "@/components/asset-media-preview";
import { AssetVideoPreview } from "@/components/assets/asset-detail-drawer";
import { CanvasNodeContent, InactiveVideoPreview } from "@/components/canvas/canvas-node-content";
import { canvasThemes } from "@/lib/canvas-theme";
import { ProjectPreview } from "@/components/canvas/canvas-project-card";
import { TeamVideoPreview } from "@/pages/team/member-video";
import { TeamCanvasCoverPreview } from "@/pages/team/team-gallery-cards";
import { WorkspaceOperationProgress } from "@/components/layout/workspace-operation-progress";
import { uploadResourceFile } from "@/services/api/resources";
import { getCanvasLodThumbnail } from "@/lib/canvas/canvas-lod-thumbnails";
import { CachedResourceImage } from "@/components/cached-resource-image";
import { CanvasNodeType } from "@/types/canvas";
import { startTeamCanvasSession } from "@/services/team-canvas-session";
import { setActiveUserScope } from "@/lib/user-scope";
import type { Asset } from "@/stores/use-asset-store";

const root = createRoot(document.getElementById("root")!);
function asset(i: number, version: string): Asset {
    const id = (i % 2 ? "video-" : "image-") + i;
    const url = "/api/resources/" + id + "/file";
    const data = { storageKey: "resource:" + id, width: 1280, height: 720, bytes: 1000 };
    const base = { id, title: id, tags: [], coverUrl: "", createdAt: "2026-01-01", updatedAt: version };
    return i % 2
        ? { ...base, kind: "video", data: { ...data, url, mimeType: "video/mp4" } }
        : { ...base, kind: "image", data: { ...data, dataUrl: url, mimeType: "image/jpeg" } };
}
const media = {
    project() {
        const nodes = ["video-denied", "video-poster"].map(id => ({
            id, title: id, type: CanvasNodeType.Video, position: { x: 0, y: 0 }, width: 320, height: 180,
            metadata: { storageKey: "resource:" + id },
        }));
        root.render(<div className="gallery">
            <ProjectPreview project={{ id: "case-1", nodes, updatedAt: "v1" }} />
            <ProjectPreview project={{ id: "case-2", nodes: [] }} emptyVariant="libtv" />
        </div>);
    },
    node(id: string, video: boolean, x: number, scale: number) {
        const node = {
            id, title: id, type: video ? CanvasNodeType.Video : CanvasNodeType.Image,
            updatedAt: "edit-" + x, position: { x, y: 0 }, width: 300, height: 180,
            metadata: { content: "/api/resources/" + id + "/file", storageKey: "resource:" + id, naturalWidth: 1280, naturalHeight: 720, mimeType: video ? "video/mp4" : "image/jpeg" },
        };
        root.render(<div style={{ width: 300, height: 180 }}>
            <CanvasNodeContent node={node} theme={canvasThemes.light} scale={scale} mediaActive={video} readOnly
                isEditingContent={false} textareaRef={{ current: null }} isBatchRoot={false} batchCount={0} batchExpanded={false}
                batchOpening={false} batchRecovering={false} onContentChange={() => {}} onStopEditing={() => {}} mentionReferences={[]} />
        </div>);
    },
    directCovers() {
        const nodes = [{ id: "img1", title: "封面", type: CanvasNodeType.Image, position: { x: 0, y: 0 }, width: 320, height: 240,
            metadata: { previewContent: "https://example.invalid/cover.png" } }];
        root.render(<div id="direct-covers" style={{ width: 300, height: 180, marginTop: 2000 }}>
            <TeamCanvasCoverPreview nodes={nodes} alt="团队项目封面" session="member-fixture" emptyKind="project" />
            <TeamCanvasCoverPreview nodes={nodes} alt="团队画布封面" session="member-fixture" emptyKind="canvas" />
        </div>);
    },
    board(id: string, wait = false) {
        const nodes = [{ id, title: id, type: CanvasNodeType.Video, position: { x: 0, y: 0 }, width: 300, height: 180, metadata: { storageKey: "resource:" + id } }];
        root.render(<div style={{ width: 300, height: 180, marginTop: wait ? 2000 : 0 }}>
            <TeamCanvasCoverPreview nodes={nodes} alt="团队画布封面" session="member-fixture" emptyKind="canvas" />
            <TeamVideoPreview storageKey={"resource:" + id} session="member-fixture" onExpired={() => {}} />
        </div>);
    },
    gallery(count = 50, version = "v1") {
        root.render(<div className="gallery">{Array.from({ length: count }, (_, i) => (
            <div key={i} data-id={i}><AssetMediaPreview asset={asset(i, version)} alt={String(i)}
                hoverPlayDelayMs={200} fallback={<span data-missing={i}>加载失败</span>} /></div>
        ))}</div>);
    },
    poster(id: string) {
        const node = { id, type: CanvasNodeType.Video, title: id, metadata: { storageKey: "resource:" + id } };
        root.render(<div className="gallery"><div><InactiveVideoPreview node={{ ...node, position: { x: 0, y: 0 }, width: 300, height: 180 }} theme={canvasThemes.light} onPlay={() => {}} /></div></div>);
    },
    image(id: string) { root.render(<CachedResourceImage storageKey={"resource:" + id} alt="查看原图" eager />); },
    video(id: string) { root.render(<AssetVideoPreview storageKey={"resource:" + id} url={"/api/resources/" + id + "/file"} title={id} className="player" />); },
    async upload(name: string) {
        root.render(<WorkspaceOperationProgress />);
        const file = new File([new Uint8Array(51 << 20)], name, { type: "video/mp4" });
        try { return (await uploadResourceFile(file, "video")).id; }
        catch (error) { return (error as Error).name; }
    },
    lod(id: string, version: string) {
        const updatedAt = String(performance.now());
        const node = { id, title: id, position: { x: 0, y: 0 }, width: 160, height: 90, updatedAt,
            type: id.startsWith("video") ? CanvasNodeType.Video : CanvasNodeType.Image,
            metadata: { storageKey: "resource:" + id, content: "/api/resources/" + id + "/file?v=" + version } };
        return new Promise<number>((resolve) => {
            const load = () => {
                const result = getCanvasLodThumbnail(node, load);
                if (result) resolve(result === "failed" ? 0 : result.width);
            };
            load();
        });
    },
    team() {
        const session = startTeamCanvasSession({ session: "member-fixture", member: { id: "person", teamId: "team" } } as any, "canvas");
        setActiveUserScope(session.scope);
    },
};
Object.assign(window, { media });
