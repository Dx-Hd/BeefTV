import { afterEach, expect, spyOn, test } from "bun:test";

import { acquireCanvasVideoPreview, CANVAS_VIDEO_PREVIEW_VERSION, canvasVideoPreviewNeedsHydration, getCachedCanvasVideoPreviewBlob, hasCachedCanvasVideoPreview } from "../src/services/canvas-video-preview";
import { endTeamCanvasSession, getTeamCanvasSession, startTeamCanvasSession } from "../src/services/team-canvas-session";
import * as thumbnails from "../src/services/resource-thumbnail";
import * as canvasVideoSourceModule from "../src/services/canvas-video-source";
import { capturePresentedVideoPoster } from "../src/lib/video-poster";
import { CanvasNodeType, type CanvasNodeData } from "../src/types/canvas";

const node = (videoPreview?: CanvasNodeData["metadata"]["videoPreview"]): CanvasNodeData => ({
    id: "video-1",
    type: CanvasNodeType.Video,
    title: "video.mp4",
    position: { x: 0, y: 0 },
    width: 720,
    height: 405,
    metadata: {
        content: "/api/resources/source/file",
        storageKey: "resource:source",
        videoPreview,
    },
});

test("legacy and source-mismatched posters are hydrated again", () => {
    expect(canvasVideoPreviewNeedsHydration(node({ content: "/api/resources/old-poster/file" }))).toBe(true);
    expect(
        canvasVideoPreviewNeedsHydration(
            node({
                content: "/api/resources/poster/file",
                captureVersion: CANVAS_VIDEO_PREVIEW_VERSION,
                sourceKey: "resource:other-source",
            }),
        ),
    ).toBe(true);
    expect(
        canvasVideoPreviewNeedsHydration(
            node({
                content: "/api/resources/poster/file",
                captureVersion: CANVAS_VIDEO_PREVIEW_VERSION,
                sourceKey: "resource:source",
            }),
        ),
    ).toBe(false);
});

test("poster capture waits for a presented video frame before drawing", async () => {
    let presented: (() => void) | undefined;
    let drawCount = 0;
    const video = Object.assign(new EventTarget(), {
        videoWidth: 1920,
        videoHeight: 1080,
        duration: 10,
        currentTime: 0.001,
        readyState: 4,
        requestVideoFrameCallback(callback: () => void) {
            presented = callback;
            return 1;
        },
        async play() {},
        pause() {},
    }) as unknown as HTMLVideoElement;
    const canvas = {
        width: 0,
        height: 0,
        getContext: () => ({
            fillStyle: "",
            fillRect() {},
            drawImage() {
                drawCount += 1;
            },
        }),
        toBlob(callback: BlobCallback) {
            callback(new Blob(["poster"], { type: "image/jpeg" }));
        },
    } as unknown as HTMLCanvasElement;

    const resultPromise = capturePresentedVideoPoster(video, canvas, { maxWidth: 400, timeoutMs: 1_000 });
    await Promise.resolve();
    expect(drawCount).toBe(0);
    presented?.();
    const result = await resultPromise;

    expect(drawCount).toBe(1);
    expect(result.width).toBe(1920);
    expect(result.height).toBe(1080);
    expect(result.poster?.type).toBe("image/jpeg");
});

test("remote posters retry only the authenticated thumbnail, with no video capture even after failure", async () => {
    const originalWindow = globalThis.window;
    const originalDocument = globalThis.document;
    const originalBitmap = globalThis.createImageBitmap;
    const acquireSpy = spyOn(canvasVideoSourceModule, "acquireCanvasVideoSource");
    let reads = 0;
    const thumbnailSpy = spyOn(thumbnails, "readResourceThumbnail").mockImplementation(async () => {
        if (++reads === 1) throw new Error("thumbnail temporarily unavailable");
        return new Blob(["poster"], { type: "image/jpeg" });
    });
    Object.assign(globalThis, {
        window: {
            location: { origin: "http://fixture.test", search: "" },
            requestIdleCallback: (cb: () => void) => { cb(); return 1; },
            cancelIdleCallback: () => {},
        },
        createImageBitmap: async () => ({ width: 400, height: 225, close() {} }),
    });
    try {
        const remote = { metadata: { storageKey: "resource:decode-fail-video", content: "/api/resources/decode-fail-video/file" } };
        const failed = acquireCanvasVideoPreview(remote);
        expect(await failed.promise).toBeNull();
        failed.release();
        const lease = acquireCanvasVideoPreview(remote);
        const preview = await lease.promise;
        lease.release();
        expect(reads).toBe(2);
        expect(acquireSpy).not.toHaveBeenCalled();
        expect(preview?.width).toBe(400);
        expect(preview?.height).toBe(225);

        const auth = { session: "synthetic-session", member: { id: "member", teamId: "team", login: "fixture", displayName: "测试成员", active: true, role: "editor" as const } };
        const sharedNode = { metadata: { storageKey: "resource:session-video", content: "/api/resources/session-video/file" } };
        const first = startTeamCanvasSession(auth, "canvas");
        const firstLease = acquireCanvasVideoPreview(sharedNode);
        expect(await firstLease.promise).not.toBeNull();
        expect(hasCachedCanvasVideoPreview(sharedNode)).toBe(true);
        expect(getCachedCanvasVideoPreviewBlob(sharedNode)).not.toBeNull();
        endTeamCanvasSession(first);
        const second = startTeamCanvasSession(auth, "canvas");
        expect(hasCachedCanvasVideoPreview(sharedNode)).toBe(false);
        expect(getCachedCanvasVideoPreviewBlob(sharedNode)).toBeNull();
        const callsBeforeSecond = reads;
        const secondLease = acquireCanvasVideoPreview(sharedNode);
        expect(await secondLease.promise).not.toBeNull();
        expect(reads).toBe(callsBeforeSecond + 1);
        firstLease.release();
        secondLease.release();

        let sourceStarted!: () => void;
        let finishSource!: (value: { width: number; height: number; close: () => void }) => void;
        let released = false;
        const started = new Promise<void>((resolve) => { sourceStarted = resolve; });
        Object.assign(globalThis, { createImageBitmap() {
            sourceStarted();
            return new Promise<{ width: number; height: number; close: () => void }>((resolve) => { finishSource = resolve; }); }
        });
        const pendingNode = { metadata: { storageKey: "resource:pending-video" } };
        const pendingLease = acquireCanvasVideoPreview(pendingNode);
        await started;
        endTeamCanvasSession(second);
        const third = startTeamCanvasSession(auth, "canvas");
        finishSource({ width: 10, height: 10, close: () => { released = true; } });
        expect(await pendingLease.promise).toBeNull();
        expect(released).toBe(true);
        expect(hasCachedCanvasVideoPreview(pendingNode)).toBe(false);
        pendingLease.release();
        endTeamCanvasSession(third);
        (globalThis.window.location as unknown as { search: string }).search = "?editor=1";
        const noSessionLease = acquireCanvasVideoPreview(sharedNode);
        expect(await noSessionLease.promise).toBeNull();
        noSessionLease.release();
    } finally {
        const active = getTeamCanvasSession();
        if (active) endTeamCanvasSession(active);
        expect(acquireSpy).not.toHaveBeenCalled();
        acquireSpy.mockRestore();
        thumbnailSpy.mockRestore();
        globalThis.createImageBitmap = originalBitmap;
        globalThis.window = originalWindow;
        globalThis.document = originalDocument;
    }
});

afterEach(() => {
    // The production capture queue is serialized; let settled microtasks flush
    // before another test replaces browser primitives.
    return Promise.resolve();
});
