import { beforeEach, expect, mock, test } from "bun:test";
import { endTeamCanvasSession, startTeamCanvasSession } from "@/services/team-canvas-session";
import type { TeamSession } from "@/services/api/team-member";

let release: () => void;
let rejected = false;
let pending: Promise<void>;
mock.module("@/stores/canvas/use-canvas-store", () => ({ flushCanvasStorePersistence: async () => {} }));
mock.module("@/services/local-workspace-repository", () => ({
    syncLocalCanvasProjectToBackend: async () => { await pending; },
    hasUnconfirmedCanvasEdits: () => rejected,
}));
const { saveCanvasForAssistant } = await import("@/services/assistant-canvas-save");
beforeEach(() => {
    rejected = false;
    pending = new Promise<void>(resolve => { release = resolve; });
});

test("assistant admission waits for the backend save acknowledgement", async () => {
    let ready = false;
    const save = saveCanvasForAssistant("canvas").then(() => { ready = true; });
    await Promise.resolve(); await Promise.resolve();
    expect(ready).toBe(false);
    release(); await save;
    expect(ready).toBe(true);
});

test("an editor change still unconfirmed after saving blocks assistant admission", async () => {
    rejected = true; release();
    await expect(saveCanvasForAssistant("canvas")).rejects.toThrow("画布还有未保存的修改");
});

test("switching team sessions while saving prevents assistant admission", async () => {
    const session = startTeamCanvasSession({ session: "synthetic", member: { id: "member", teamId: "team", role: "editor" } } as TeamSession, "canvas");
    const save = saveCanvasForAssistant("canvas", session);
    await Promise.resolve();
    endTeamCanvasSession(session);
    release();
    await expect(save).rejects.toThrow("团队已切换");
});
