import type { App } from "antd";
import { generationErrorMessage } from "@/lib/generation-error";
import { debugIdLine, joinSentences, sanitizeProviderText } from "@/lib/generation-error-classifiers";
import { ApiError } from "@/services/api/request";
import { TeamGenerationQuoteError, TeamGenerationUncertainError, teamCanvasGeneration } from "@/services/team-canvas-generation";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { assertCanvasSaveOwner, captureCanvasSaveOwner } from "@/services/canvas-backend-save-owner";
import type { TeamGenerationCharge } from "@/services/api/team-member";

type CanvasModal = ReturnType<typeof App.useApp>["modal"];
type RecoverySync = (session: TeamCanvasSession, charges: TeamGenerationCharge[], assertCurrent: () => void) => Promise<void>;

export function teamGenerationFailureMessage(error: unknown) {
    if (error instanceof TeamGenerationQuoteError || error instanceof TeamGenerationUncertainError) return error.message;
    if (error instanceof ApiError && (error.status === 400 || (error.status === 409 && error.reason === "team_generation_changed"))) {
        const message = sanitizeProviderText(error.message);
        if (message) return joinSentences(message, debugIdLine(undefined, error.requestId));
    }
    return generationErrorMessage(error);
}

export function showTeamGenerationFeedback(modal: CanvasModal, session: TeamCanvasSession | undefined, error: unknown, fallback: string, title = "团队生成提示", recoverySync?: RecoverySync) {
    const content = error instanceof Error ? error.message : fallback;
    if (!(error instanceof TeamGenerationUncertainError) || !session) {
        return modal.warning({ title, content, okText: "知道了", centered: true });
    }
    const owner = captureCanvasSaveOwner();
    return modal.confirm({
        title,
        content,
        okText: "核对原操作",
        cancelText: "稍后",
        centered: true,
        onOk: async () => {
            try {
                const assertCurrent = () => {
                    requireCurrentTeamCanvasSession(session);
                    if (owner.team !== session) throw new DOMException("Aborted", "AbortError");
                    assertCanvasSaveOwner(owner, session.canvasId);
                };
                assertCurrent();
                const sync = recoverySync ?? (await import("./team-canvas-generation-executor")).syncTeamGenerationCanvas;
                assertCurrent();
                const charges = await teamCanvasGeneration.restore(session, async (_document, items) => sync(session, items, assertCurrent));
                assertCurrent();
                modal.info({ title: "已核对原生成操作", content: charges.length ? "已恢复上次团队生成，请查看画布任务状态；本次没有重新生成。" : "当前没有待核对的生成操作，请查看画布任务状态。", okText: "知道了", centered: true });
            } catch (cause) {
                try {
                    requireCurrentTeamCanvasSession(session);
                    if (owner.team !== session) return;
                    assertCanvasSaveOwner(owner, session.canvasId);
                } catch {
                    return;
                }
                showTeamGenerationFeedback(modal, session, cause, "原生成操作尚未确认，请稍后核对，暂勿重新生成。", "原生成操作待核对", recoverySync);
            }
        },
    });
}

/** Only wraps preparation reads, never task creation or paid generation. A late
 * read may finish, but its result cannot resume the submission that timed out. */
export function waitForCanvasPreparation<T>(read: () => Promise<T>, signal: AbortSignal, timeoutMs = 60_000): Promise<T> {
    return new Promise<T>((resolve, reject) => {
        let settled = false;
        let timer: ReturnType<typeof setTimeout>;
        const finish = (complete: () => void) => {
            if (settled) return;
            settled = true;
            clearTimeout(timer);
            signal.removeEventListener("abort", abort);
            complete();
        };
        const abort = () => finish(() => reject(new DOMException("Aborted", "AbortError")));
        if (signal.aborted) return abort();
        signal.addEventListener("abort", abort, { once: true });
        timer = setTimeout(() => {
            const error = new Error("准备生成素材超时，尚未提交生成任务。请检查参考素材后重试。");
            error.name = "CanvasPreparationTimeoutError";
            finish(() => reject(error));
        }, timeoutMs);
        Promise.resolve().then(() => {
            signal.throwIfAborted();
            return read();
        }).then((value) => finish(() => resolve(value)), (error) => finish(() => reject(error)));
    });
}

export function confirmCanvasGeneration(
    open: (callbacks: { onOk: () => void; onCancel: () => void; afterClose: () => void }) => { destroy: () => void },
    signal: AbortSignal,
): Promise<boolean> {
    return new Promise((resolve) => {
        let dialog: { destroy: () => void } | undefined;
        const finish = (accepted: boolean) => {
            signal.removeEventListener("abort", abort);
            resolve(accepted && !signal.aborted);
        };
        const abort = () => { finish(false); dialog?.destroy(); };
        if (signal.aborted) return finish(false);
        signal.addEventListener("abort", abort, { once: true });
        try {
            dialog = open({ onOk: () => finish(true), onCancel: () => finish(false), afterClose: () => finish(false) });
            if (signal.aborted) dialog.destroy();
        } catch (error) {
            signal.removeEventListener("abort", abort);
            throw error;
        }
    });
}
