import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { getActiveUserScope } from "@/lib/user-scope";
import { ApiError } from "@/services/api/request";
import { getTeamCanvasSession, requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

export type TeamDrawingContext = { session: TeamCanvasSession; scope: string };

export function teamDrawingContext(projectId: string, write = false): TeamDrawingContext | undefined {
    const session = getTeamCanvasSession();
    if (!session) return undefined;
    requireCurrentTeamCanvasSession(session);
    const scope = getActiveUserScope();
    const expected = isEmbeddedRuntime() ? `embedded-workspace-v1:${session.scope}` : session.scope;
    if (session.canvasId !== projectId || scope !== expected) throw new Error("团队画布已切换，请重新打开绘图");
    if (write && session.auth.member.role === "viewer") throw new ApiError("查看成员不能修改绘图", { status: 403 });
    return { session, scope };
}

export function requireTeamDrawingContext(context?: TeamDrawingContext) {
    if (!context) {
        if (getTeamCanvasSession()) throw new Error("团队画布已切换，请重新打开绘图");
        return;
    }
    requireCurrentTeamCanvasSession(context.session);
    if (getActiveUserScope() !== context.scope) throw new Error("团队画布已切换，请重新打开绘图");
}

type DrawingState = { operations: number; exportGuard?: TeamDrawingExportGuard };
type ExportState = { key: string; context: TeamDrawingContext; state: DrawingState; pending: number; acquired: boolean; released: boolean; releaseBrowser?: () => void };
export type TeamDrawingExportGuard = { readonly canvasId: string; assertHeld: () => void; release: () => void };

const states = new Map<string, DrawingState>();
const exports = new WeakMap<TeamDrawingExportGuard, ExportState>();

function drawingState(context: TeamDrawingContext, canvasId: string) {
    const key = JSON.stringify([context.session.auth.member.teamId, canvasId]);
    let state = states.get(key);
    if (!state) { state = { operations: 0 }; states.set(key, state); }
    return { key, state };
}

function cleanState(key: string, state: DrawingState) {
    if (!state.operations && !state.exportGuard && states.get(key) === state) states.delete(key);
}

function acquireBrowserLock(key: string, mode: "shared" | "exclusive", busyMessage?: string): Promise<() => void> {
    if (typeof window === "undefined") return Promise.resolve(() => {});
    if (!navigator.locks) return Promise.reject(new Error("当前浏览器不支持安全绘图锁"));
    return new Promise((resolve, reject) => {
        const request = navigator.locks.request(`team-drawing:${key}`, { mode, ifAvailable: true }, (lock) => {
            if (!lock) {
                reject(new Error(busyMessage || (mode === "exclusive" ? "绘图正在编辑或保存，请完成后再导出" : "绘图正在导出，请稍后重试")));
                return;
            }
            return new Promise<void>((release) => {
                let released = false;
                resolve(() => { if (!released) { released = true; release(); } });
            });
        });
        void request.catch(reject);
    });
}

export function assertTeamDrawingIdle(canvasId: string) {
    const context = teamDrawingContext(canvasId);
    if (!context) throw new Error("团队画布会话不可用");
    const { key, state } = drawingState(context, canvasId);
    const busy = state.operations > 0 || Boolean(state.exportGuard);
    cleanState(key, state);
    if (busy) throw new Error("绘图正在编辑、保存或导出，请稍后重试");
}

export function acquireTeamDrawingExportGuard(canvasId: string, purpose: "export" | "copy" = "export"): Promise<TeamDrawingExportGuard> {
    const context = teamDrawingContext(canvasId);
    if (!context) throw new Error("团队画布会话不可用");
    const { key, state } = drawingState(context, canvasId);
    if (state.operations || state.exportGuard) throw new Error("绘图正在编辑、保存或导出，请稍后重试");
    const held: ExportState = { key, context, state, pending: 0, acquired: false, released: false };
    const guard: TeamDrawingExportGuard = {
        canvasId,
        assertHeld: () => {
            requireTeamDrawingContext(context);
            if (!held.acquired || held.released || state.exportGuard !== guard || exports.get(guard) !== held) throw new Error("绘图导出锁无效或已释放");
        },
        release: () => {
            if (held.released) return;
            held.released = true;
            finishExportGuard(guard, held);
        },
    };
    state.exportGuard = guard;
    exports.set(guard, held);
    return acquireBrowserLock(key, "exclusive", purpose === "copy" ? "绘图正在编辑或保存，请完成后再复制" : undefined).then((release) => {
        held.releaseBrowser = release;
        requireTeamDrawingContext(context);
        if (held.released) throw new Error("绘图导出锁已释放");
        held.acquired = true;
        return guard;
    }).catch((error) => { guard.release(); throw error; });
}

function finishExportGuard(guard: TeamDrawingExportGuard, held: ExportState) {
    if (!held.released || held.pending) return;
    held.releaseBrowser?.();
    if (held.state.exportGuard === guard) held.state.exportGuard = undefined;
    exports.delete(guard);
    cleanState(held.key, held.state);
}

export function acquireTeamDrawingOperation(canvasId: string, exportGuard?: TeamDrawingExportGuard): Promise<() => void> {
    const context = teamDrawingContext(canvasId);
    if (!context) {
        if (exportGuard) throw new Error("团队画布会话不可用");
        return Promise.resolve(() => {});
    }
    const { key, state } = drawingState(context, canvasId);
    if (exportGuard) {
        const held = exports.get(exportGuard);
        if (!held || !held.acquired || held.released || held.key !== key || held.state !== state || state.exportGuard !== exportGuard || held.context.session !== context.session) {
            throw new Error("绘图导出锁无效或已释放");
        }
        requireTeamDrawingContext(held.context);
        held.pending += 1;
        let done = false;
        return Promise.resolve(() => {
            if (done) return;
            done = true;
            held.pending -= 1;
            finishExportGuard(exportGuard, held);
        });
    }
    if (state.exportGuard) throw new Error("绘图正在导出，请稍后重试");
    state.operations += 1;
    let released = false;
    return acquireBrowserLock(key, "shared").then((releaseBrowser) => {
        try {
            requireTeamDrawingContext(context);
        } catch (error) {
            releaseBrowser();
            throw error;
        }
        return () => {
            if (released) return;
            released = true;
            releaseBrowser();
            state.operations -= 1;
            cleanState(key, state);
        };
    }).catch((error) => {
        state.operations -= 1;
        cleanState(key, state);
        throw error;
    });
}

export function guardedTeamDrawingOperation<A extends unknown[], R>(
    operation: (canvasId: string, ...args: A) => Promise<R>,
    exportGuardForArgs?: (...args: A) => TeamDrawingExportGuard | undefined,
) {
    return async (canvasId: string, ...args: A): Promise<R> => {
        const release = await acquireTeamDrawingOperation(canvasId, exportGuardForArgs?.(...args));
        try { return await operation(canvasId, ...args); }
        finally { release(); }
    };
}
