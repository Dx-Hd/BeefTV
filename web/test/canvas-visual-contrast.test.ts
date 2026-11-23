import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import { canvasThemes } from "../src/lib/canvas-theme";
import { CanvasNode } from "../src/components/canvas/canvas-node";
import { CanvasNodeType, type CanvasNodeData } from "../src/types/canvas";

describe("canvas visual contrast", () => {
    test("keeps the canvas substrate distinct from node surfaces in both themes", () => {
        for (const theme of Object.values(canvasThemes)) {
            expect(theme.canvas.background).not.toBe(theme.node.fill);
            expect(theme.node.panel).not.toBe(theme.canvas.background);
        }
    });

    test("keeps the approved light and dark canvas surface colors", () => {
        expect(canvasThemes.light.canvas.background).toBe("#f0f0f0");
        expect(canvasThemes.light.node.fill).toBe("#ffffff");
        expect(canvasThemes.light.node.edge).toBe("rgba(15,23,42,.16)");
        expect(canvasThemes.light.node.shadow).toBe("0 6px 18px rgba(15,23,42,.08)");
        expect(canvasThemes.light.node.hoverShadow).toBe("0 10px 24px rgba(15,23,42,.12)");
        expect(canvasThemes.light.toolbar.panel).toBe("rgba(255,255,255,.94)");
        expect(canvasThemes.light.spatial.elevated).toBe("rgba(255,255,255,.94)");

        expect(canvasThemes.dark.canvas.background).toBe("#111111");
        expect(canvasThemes.dark.node.fill).toBe("#181818");
        expect(canvasThemes.dark.node.edge).toBe("rgba(242,242,242,.10)");
        expect(canvasThemes.dark.node.shadow).toBe("0 18px 40px -16px rgba(0,0,0,.82)");
        expect(canvasThemes.dark.node.hoverShadow).toBe("0 26px 54px -14px rgba(0,0,0,.88)");
        expect(canvasThemes.dark.toolbar.panel).toBe("rgba(22,22,22,.94)");
        expect(canvasThemes.dark.toolbar.border).toBe("rgba(242,242,242,.10)");
        expect(canvasThemes.dark.spatial.elevated).toBe("rgba(24,24,24,.97)");
    });

    test("keeps the approved light and dark grid colors", () => {
        expect(canvasThemes.light.canvas.dot).toBe("rgba(0,0,0,.80)");
        expect(canvasThemes.light.canvas.line).toBe("rgba(0,0,0,.80)");
        expect(canvasThemes.dark.canvas.dot).toBe("#282828");
        expect(canvasThemes.dark.canvas.line).toBe("#282828");
    });

    test("renders the standard node border and fill from the dark theme", () => {
        const node: CanvasNodeData = { id: "ordinary-video", type: CanvasNodeType.Video, title: "视频", position: { x: 0, y: 0 }, width: 300, height: 200, metadata: {} };
        const markup = renderToStaticMarkup(createElement(CanvasNode, {
            data: node, scale: 1, isSelected: false, isRelated: false, isFocusRelated: false,
            isConnectionTarget: false, showImageInfo: false,
            onMouseDown: () => {}, onHoverStart: () => {}, onHoverEnd: () => {},
            onConnectStart: () => {}, onResize: () => {}, onContentChange: () => {}, onContextMenu: () => {},
        }));
        const shell = markup.match(/class="canvas-node-shell[^\"]*"[^>]*style="([^"]*)"/)?.[1];
        expect(shell).toContain(`border:1px solid ${canvasThemes.dark.node.stroke}`);
        expect(shell).toContain(`background:${canvasThemes.dark.node.fill}`);
    });
});
