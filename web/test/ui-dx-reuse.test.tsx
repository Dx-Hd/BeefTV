import { describe, expect, test } from "bun:test";
import { App } from "antd";
import { renderToStaticMarkup } from "react-dom/server.node";

import { buildWorkspaceNav } from "@/components/layout/workspace-nav-config";
import { ConnectionPath } from "@/components/canvas/canvas-connections";
import { VideoSettingsPanel } from "@/components/video-settings-panel";
import { canvasThemes } from "@/lib/canvas-theme";
import { defaultModelCapabilityConfig } from "@/lib/model-capabilities";
import { CanvasProjectSelectionToolbarContent } from "@/pages/canvas/canvas-project-selection-toolbar";
import { TeamPane } from "@/pages/settings/team-pane";
import { TeamMemberAdmin } from "@/pages/team/member-admin";
import { TeamCanvasesGallery, TeamProjectsGallery } from "@/pages/team/team-gallery-cards";
import { setTeamAccountSession } from "@/services/team-account-session";
import { createModelChannel, defaultConfig, normalizeConfigSnapshot } from "@/stores/use-config-store";
import { CanvasNodeType } from "@/types/canvas";

describe("UI 复用体验细节验收", () => {
    test("视频时长连续滑块使用小手型光标（cursor-pointer）", () => {
        const video = defaultModelCapabilityConfig("openai-videos", "unknown").video!;
        video.duration = { selection: "range", min: 2, max: 15, step: 1, default: 5 };
        const model = "video-studio-1";
        const channel = createModelChannel({
            id: "test-ch",
            baseUrl: "https://example.invalid",
            models: [model],
            modelProfiles: [{
                model,
                capability: "video",
                protocol: "openai-videos",
                videoCapabilitiesVersion: "server-v2",
                capabilityConfig: { version: 1, video },
            }],
        });
        const config = normalizeConfigSnapshot({
            config: {
                ...defaultConfig,
                channels: [channel],
                model: `${channel.id}::${model}`,
                videoModel: `${channel.id}::${model}`,
            },
        }).config;

        const html = renderToStaticMarkup(
            <VideoSettingsPanel config={config} theme={canvasThemes.dark} onConfigChange={() => {}} />,
        );
        expect(html).toContain("video-duration-range");
        expect(html).toContain("cursor-pointer");
        expect(html).not.toContain("cursor-ew-resize");
    });

    test("多选悬浮工具栏直接暴露「按连线整理」按钮并带 Alt+L 提示", () => {
        const html = renderToStaticMarkup(
            <CanvasProjectSelectionToolbarContent
                count={2}
                isProjectLinked={false}
                nodes={[
                    { id: "n1", type: CanvasNodeType.Text, title: "文本", position: { x: 0, y: 0 }, width: 200, height: 120 },
                    { id: "n2", type: CanvasNodeType.Image, title: "图片", position: { x: 260, y: 0 }, width: 200, height: 120 },
                ]}
                selectedNodeIds={new Set(["n1", "n2"])}
                onArrange={() => {}}
                onSaveAssets={async () => {}}
                onDuplicate={() => {}}
                onGroup={() => {}}
                onDownload={async () => {}}
            />,
        );
        expect(html).toContain("按连线整理");
        expect(html).toContain('title="按连线整理 (Alt+L)"');
    });

    test("团队项目与团队画布渲染为多列封面卡片画廊并保留角色权限边界", () => {
        const projects = [
            { id: "p1", name: "第一集分镜", status: "active" as const, revision: 2, canvasCount: 1 },
        ];
        const canvases = [
            {
                id: "c1",
                title: "主镜头画布",
                projectId: "p1",
                revision: 3,
                nodeCount: 1000,
                nodes: [
                    { id: "img1", type: CanvasNodeType.Image, title: "封面", position: { x: 0, y: 0 }, width: 320, height: 240, metadata: { previewContent: "https://example.invalid/cover.png" } },
                ],
            },
        ];

        const adminHtml = renderToStaticMarkup(
            <>
                <TeamProjectsGallery
                    session="s"
                    projects={projects}
                    canvases={canvases}
                    editable={true}
                    isAdmin={true}
                    busy={false}
                    loading={false}
                    projectName=""
                    keyword=""
                    selectedFilter="all"
                    editingProject=""
                    renameProjectName=""
                    onKeywordChange={() => {}}
                    onSelectFilter={() => {}}
                    onProjectNameChange={() => {}}
                    onCreateProject={() => {}}
                    onStartRename={() => {}}
                    onRenameValueChange={() => {}}
                    onSaveRename={() => {}}
                    onCancelRename={() => {}}
                    onRemoveProject={() => {}}
                />
                <TeamCanvasesGallery
                    session="s"
                    canvases={canvases}
                    projects={projects}
                    editable={true}
                    isAdmin={true}
                    busy={false}
                    loading={false}
                    canvasName=""
                    canvasUncertain={false}
                    keyword=""
                    selectedFilter="all"
                    onKeywordChange={() => {}}
                    onSelectFilter={() => {}}
                    onCanvasNameChange={() => {}}
                    onCreateCanvas={() => {}}
                    onAssignProject={() => {}}
                    onOpenCanvas={() => {}}
                    onRemoveCanvas={() => {}}
                />
            </>,
        );
        expect(adminHtml).toContain("team-member-card-grid");
        expect(adminHtml.match(/class="team-member-gallery-cover"/g)).toHaveLength(2);
        // SSR 只输出封面容器。滚动入视口后的真实加载行为由 resource-preview.browser 覆盖。
        expect(adminHtml).not.toContain("https://example.invalid/cover.png");
        expect(adminHtml.match(/1000 个节点/g)).toHaveLength(2);
        expect(adminHtml).toContain("全部画布");
        expect(adminHtml).toContain("删除项目");
        expect(adminHtml).toContain("删除画布");
        expect(adminHtml).toContain("重命名项目");
        expect(adminHtml).toContain("打开");

        const viewerHtml = renderToStaticMarkup(
            <TeamCanvasesGallery
                session="s"
                canvases={canvases}
                projects={projects}
                editable={false}
                isAdmin={false}
                busy={false}
                loading={false}
                canvasName=""
                canvasUncertain={false}
                keyword=""
                selectedFilter="all"
                onKeywordChange={() => {}}
                onSelectFilter={() => {}}
                onCanvasNameChange={() => {}}
                onCreateCanvas={() => {}}
                onAssignProject={() => {}}
                onOpenCanvas={() => {}}
                onRemoveCanvas={() => {}}
            />,
        );
        expect(viewerHtml).toContain("第一集分镜");
        expect(viewerHtml).not.toContain("删除画布");
        expect(viewerHtml).not.toContain("创建画布");
    });

    test("团队管理页不再显示「成员技能授权」，技能对团队成员默认可用", () => {
        const member = { id: "m1", teamId: "t1", login: "admin", displayName: "管理员", role: "owner", active: true } as never;
        const html = renderToStaticMarkup(
            <App>
                <TeamMemberAdmin auth={{ member, session: "s" }} usage={[]} onExpired={() => {}} />
            </App>,
        );
        expect(html).not.toContain("成员技能授权");
        expect(html).not.toContain("选择成员并授权技能版本");
    });

    test("系统与配置红框菜单项仅对最高权限账号或已授权账号可见", () => {
        const features = { pluginCenterEnabled: true, customChannelsEnabled: true, teamEnabled: true } as never;
        const collectTitles = (account?: Parameters<typeof buildWorkspaceNav>[3]) =>
            buildWorkspaceNav(features, false, "DXTV", account).groups.flatMap((g) => g.items.map((item) => item.title));

        const guestTitles = collectTitles(undefined);
        expect(guestTitles).not.toContain("模型配置");
        expect(guestTitles).not.toContain("存储设置");
        expect(guestTitles).not.toContain("积分定价");
        expect(guestTitles).not.toContain("DXTV MCP");
        expect(guestTitles).toContain("团队管理");

        const ordinaryTitles = collectTitles({
            session: "",
            teams: [],
            user: { id: "u2", login: "user", displayName: "普通成员", active: true, isSuperAdmin: false, permissions: [], createdAt: "" },
        });
        expect(ordinaryTitles).not.toContain("模型配置");
        expect(ordinaryTitles).not.toContain("存储设置");
        expect(ordinaryTitles).not.toContain("积分定价");
        expect(ordinaryTitles).not.toContain("DXTV MCP");

        const partialTitles = collectTitles({
            session: "",
            teams: [],
            user: { id: "u2", login: "user", displayName: "普通成员", active: true, isSuperAdmin: false, permissions: ["channels", "agents"], createdAt: "" },
        });
        expect(partialTitles).toContain("模型配置");
        expect(partialTitles).toContain("DXTV MCP");
        expect(partialTitles).not.toContain("存储设置");
        expect(partialTitles).not.toContain("积分定价");

        const superTitles = collectTitles({
            session: "",
            teams: [],
            user: { id: "u1", login: "root", displayName: "超级管理员", active: true, isSuperAdmin: true, permissions: ["channels", "storage", "points", "agents"], createdAt: "" },
        });
        expect(superTitles).toContain("模型配置");
        expect(superTitles).toContain("存储设置");
        expect(superTitles).toContain("积分定价");
        expect(superTitles).toContain("DXTV MCP");

        try {
            setTeamAccountSession({
                session: "",
                teams: [],
                user: { id: "u2", login: "user", displayName: "普通成员", active: true, isSuperAdmin: false, permissions: [], createdAt: "" },
            });
            const ordinaryHtml = renderToStaticMarkup(<App><TeamPane /></App>);
            expect(ordinaryHtml).not.toContain("系统功能权限");

            setTeamAccountSession({
                session: "",
                teams: [],
                user: { id: "u1", login: "root", displayName: "超级管理员", active: true, isSuperAdmin: true, permissions: ["channels", "storage", "points", "agents"], createdAt: "" },
            });
            const adminHtml = renderToStaticMarkup(<App><TeamPane /></App>);
            expect(adminHtml).toContain("系统功能权限");
        } finally {
            setTeamAccountSession(undefined);
        }
    });

    test("非选中态普通节点连线也渲染流光动态脉冲（canvas-connection-comet）", () => {
        const from = { id: "img-1", type: CanvasNodeType.Image, title: "图1", position: { x: 0, y: 0 }, width: 200, height: 150 };
        const to = { id: "vid-1", type: CanvasNodeType.Video, title: "视频", position: { x: 400, y: 0 }, width: 200, height: 150 };
        const html = renderToStaticMarkup(
            <svg>
                <ConnectionPath
                    connection={{ id: "edge-1", fromNodeId: from.id, toNodeId: to.id }}
                    from={from}
                    to={to}
                    active={false}
                    onSelect={() => {}}
                />
            </svg>,
        );
        expect(html).toContain("canvas-connection-line");
        expect(html).toContain("canvas-connection-comet");
        expect(html).toContain('stroke-dasharray="16 118"');
    });
});
