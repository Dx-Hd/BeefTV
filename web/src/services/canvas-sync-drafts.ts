import { getActiveUserScope } from "@/lib/user-scope";
import { saveCanvasDraft } from "@/lib/canvas/canvas-cache-partitions";
import { withCanvasStorePersistenceLock, type CanvasProject } from "@/stores/canvas/use-canvas-store";
import { withGenerationArtifactCommitLock } from "@/services/generation-asset-repository";

export { readAllCanvasSyncDrafts, readCanvasSyncDrafts, type CanvasSyncDraft } from "@/lib/canvas/canvas-conflict-drafts";

export async function preserveCanvasSyncDraft(project: CanvasProject, scope = getActiveUserScope()) {
    const snapshot = structuredClone(project);
    return withGenerationArtifactCommitLock(scope, () =>
        withCanvasStorePersistenceLock(scope, () => saveCanvasDraft(scope, snapshot)),
    );
}
