import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router";
import { App } from "antd";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { CanvasNodePromptPanel } from "@/components/canvas/canvas-node-prompt-panel";
import { CanvasNodeType } from "@/types/canvas";

test("all canvas prompt footers omit the preset trigger", async () => {
    const panel = await Bun.file(new URL("../src/components/canvas/canvas-node-prompt-panel.tsx", import.meta.url)).text();
    const footer = panel.slice(panel.indexOf("const renderComposerControls"), panel.indexOf("const renderPromptEditor"));
    expect(footer.match(/<CanvasPresetPicker/g)?.length ?? 0).toBe(0);
    const configComposer = await Bun.file(new URL("../src/components/canvas/canvas-config-composer.tsx", import.meta.url)).text();
    expect(configComposer.match(/<CanvasPresetPicker/g)?.length ?? 0).toBe(0);
});

test("video prompt keeps the camera action in its footer without redundant tools", () => {
    const noop = () => {};
    const client = new QueryClient({ defaultOptions: { queries: { retry: false, enabled: false } } });
    const view = createElement(CanvasNodePromptPanel, {
        projectId: "fixture", isRunning: false, onPromptChange: noop, onConfigChange: noop, onGenerate: noop,
        node: { id: "clip", type: CanvasNodeType.Video, title: "视频", position: { x: 0, y: 0 }, width: 440, height: 260,
            metadata: { status: "idle", prompt: "walk" } }, mentionReferences: [],
    });
    const panel = renderToStaticMarkup(createElement(MemoryRouter, null,
        createElement(QueryClientProvider, { client }, createElement(App, null, view))));
    const controls = panel.indexOf("canvas-node-composer-footer-controls");
    expect(controls).toBeGreaterThan(0);
    expect(panel.slice(controls)).toContain('aria-label="镜头"');
    expect(panel.slice(0, controls)).not.toContain('aria-label="镜头"');
    for (const label of ["参考","标记","特效","角色库"]) expect(panel).not.toContain(`aria-label="${label}"`);
    client.clear();
});
