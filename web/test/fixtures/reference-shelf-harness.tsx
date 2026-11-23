import { useState } from "react";
import { createRoot } from "react-dom/client";
import { ConfigProvider } from "antd";
import { ConnectedReferenceShelf } from "../../src/components/canvas/canvas-node-reference-shelf";
import { canvasThemes } from "../../src/lib/canvas-theme";
import type { CanvasResourceReference } from "../../src/lib/canvas/canvas-resource-references";

const image = `data:image/svg+xml,${encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="320" height="200" viewBox="0 0 320 200"><rect width="320" height="200" fill="#4b6380"/><circle cx="160" cy="76" r="40" fill="#efbc84"/><path d="M70 200c5-65 45-90 90-90s85 25 90 90" fill="#263447"/></svg>')}`;
const initialReferences: CanvasResourceReference[] = [
    { id: "image-1", nodeId: "node-1", kind: "image", label: "图片1", title: "角色参考图", previewUrl: image, active: true },
    { id: "image-2", nodeId: "node-2", kind: "image", label: "图片2", title: "场景参考图", previewUrl: image, active: true },
    { id: "text-1", nodeId: "node-3", kind: "text", label: "文本1", title: "剧情文本", active: true },
];

function Harness() {
    const video = new URLSearchParams(location.search).has("video");
    const withAsset = new URLSearchParams(location.search).has("assets");
    const [references, setReferences] = useState(() => withAsset ? [...initialReferences, { id: "asset:library", nodeId: "", assetId: "library", kind: "image" as const, label: "图片3", title: "素材原名", previewUrl: image, active: true }] : initialReferences);
    const [inserted, setInserted] = useState<string[]>([]);
    const [removed, setRemoved] = useState<string[]>([]);
    const [reordered, setReordered] = useState<string[]>([]);
    return <ConfigProvider theme={{ token: { motion: false } }}>
        <ConnectedReferenceShelf
            references={references}
            theme={canvasThemes.light}
            {...(video ? { previewImagesOnClick: true } : {})}
            onInsert={(reference) => setInserted((items) => [...items, reference.id])}
            onReorder={withAsset ? setReordered : undefined}
            onRemove={(reference) => {
                setRemoved((items) => [...items, reference.id]);
                setReferences((items) => items.filter((item) => item.id !== reference.id));
            }}
        />
        <output data-testid="inserted">{inserted.join(",")}</output>
        <output data-testid="removed">{removed.join(",")}</output>
        <output data-testid="reordered">{reordered.join(",")}</output>
    </ConfigProvider>;
}

createRoot(document.getElementById("root")!).render(<Harness />);
