import { useState } from "react";
import { createRoot } from "react-dom/client";
import { App, ConfigProvider } from "antd";
import { BrowserRouter, Routes, Route } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import TasksPage from "@/pages/tasks";
import { ChannelModelSettings } from "@/pages/settings/channel-model-settings";
import { useModelConnectionTests } from "@/stores/use-model-connection-tests";
import { CanvasVersionCompareModal } from "@/components/canvas/canvas-version-compare-modal";
import { CanvasTimelineDialog } from "@/components/canvas/canvas-timeline-dialog";
import { useCanvasTimelineAssetInsert } from "@/pages/canvas/use-canvas-timeline-asset-insert";
import TeamMemberPage from "@/pages/team/member-page";
import type { CanvasNodeData } from "@/types/canvas";
import type { ModelChannel } from "@/stores/use-config-store";
import type { TimelineProject } from "@/types/timeline";

const channel = {
    id: "fixture",
    name: "测试",
    baseUrl: "https://example.invalid",
    apiKey: "fixture-only",
    apiFormat: "openai",
    enabled: true,
    models: ["fixture-image"],
    modelProfiles: [{ model: "fixture-image", capability: "image", protocol: "openai-image" }],
} as ModelChannel;
useModelConnectionTests.getState().record(channel, "fixture-image", { success: true, detail: "已完成图片生成", taskId: "model-result" });
const versions = ["长版", "短版"].map((title, i) => ({ id: String(i), type: "video", title, metadata: { versionLabel: "V" + (i + 1), content: location.origin + (i ? "/welcome/charge/sequence.mp4" : "/long-fixture.mp4") } }) as CanvasNodeData);
function Compare() {
    const [primary, setPrimary] = useState("");
    return <CanvasVersionCompareModal open versions={versions.map((node) => ({ ...node, metadata: { ...node.metadata, versionPrimary: node.id === primary } }))} onClose={() => {}} onSetPrimary={setPrimary} onFocus={() => {}} />;
}
const png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=";
function Timeline() {
    const [picker, setPicker] = useState(false);
    const [saved, setSaved] = useState<TimelineProject | null>(() => JSON.parse(sessionStorage.getItem("fixture-timeline") || "null"));
    const insert = useCanvasTimelineAssetInsert({ refetchLinkedProject: async () => {}, handleAssetsInsert: async () => [], handleProjectAssetsInsert: async () => [], openAssetsAtPosition: () => setPicker(true) });
    return (
        <>
            <CanvasTimelineDialog
                open
                node={versions[0]}
                nodes={[]}
                timeline={saved}
                onClose={() => {}}
                onSave={(project) => {
                    setSaved(project);
                    sessionStorage.setItem("fixture-timeline", JSON.stringify(project));
                }}
                onSaveSubtitles={() => {}}
                onCreateAssembledNode={async () => null}
                onUploadLocalFiles={async () => []}
                onOpenAssetLibrary={insert.openTimelineAssetLibrary}
                addMediaToTimelineRef={insert.timelineMediaAddRef}
            />
            {picker && (
                <button
                    style={{ position: "fixed", top: 0, zIndex: 9999 }}
                    onClick={() => {
                        void insert
                            .handleLibraryAssetsInsert([
                                { kind: "image", assetId: "a", title: "分镜甲", dataUrl: png },
                                { kind: "image", assetId: "b", title: "分镜乙", dataUrl: png },
                                { kind: "audio", assetId: "c", title: "配音", url: "/voice-fixture.wav", durationMs: 2000 },
                            ])
                            .then(() => setPicker(false));
                    }}
                >
                    插入两张分镜图和一条配音
                </button>
            )}
        </>
    );
}
createRoot(document.getElementById("root")!).render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <ConfigProvider button={{ autoInsertSpace: false }}>
            <App>
                <BrowserRouter>
                    <Routes>
                        <Route path="/settings-test" element={<ChannelModelSettings draft={new URLSearchParams(location.search).has("draft")} channel={channel} onChange={() => {}} focusModel={{ model: "fixture-image", token: 1 }} />} />
                        <Route path="/tasks" element={<TasksPage />} />
                        <Route path="/team-test" element={<TeamMemberPage />} />
                        <Route path="/compare-test" element={<Compare />} />
                        <Route path="/edit-test" element={<Timeline />} />
                    </Routes>
                </BrowserRouter>
            </App>
        </ConfigProvider>
    </QueryClientProvider>,
);
