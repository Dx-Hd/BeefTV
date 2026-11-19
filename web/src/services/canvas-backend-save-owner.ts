import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import { getTeamCanvasSession, isTeamCanvasContext, type TeamCanvasSession } from "@/services/team-canvas-session";

export type CanvasSaveOwner = { scope: string; team: TeamCanvasSession | undefined; namespaceEpoch: number };

let canvasNamespaceEpoch = 0;
let teamOperationOwners = new WeakMap<TeamCanvasSession, Map<string, number>>();
onStorageNamespaceChange(() => { canvasNamespaceEpoch += 1; });

function operationKey(owner: CanvasSaveOwner, id: string, operationId: string) {
    return `${owner.scope}\0${id}\0${operationId}`;
}

export function rememberCanvasSaveOperation(owner: CanvasSaveOwner, id: string, operationId: string) {
    if (!owner.team) return;
    let operations = teamOperationOwners.get(owner.team);
    if (!operations) { operations = new Map(); teamOperationOwners.set(owner.team, operations); }
    operations.set(operationKey(owner, id, operationId), owner.namespaceEpoch);
}

export function ownsCanvasSaveOperation(owner: CanvasSaveOwner, id: string, operationId: string) {
    return !owner.team || teamOperationOwners.get(owner.team)?.get(operationKey(owner, id, operationId)) === owner.namespaceEpoch;
}

export function forgetCanvasSaveOperation(owner: CanvasSaveOwner, id: string, operationId: string) {
    if (owner.team) teamOperationOwners.get(owner.team)?.delete(operationKey(owner, id, operationId));
}

export function resetCanvasSaveOperations() {
    teamOperationOwners = new WeakMap();
}

export function captureCanvasSaveOwner(): CanvasSaveOwner {
    return { scope: getActiveUserScope(), team: getTeamCanvasSession(), namespaceEpoch: canvasNamespaceEpoch };
}

export function assertCanvasSaveOwner(owner: CanvasSaveOwner, id: string) {
    if (!owner.team) {
        if (getTeamCanvasSession() || isTeamCanvasContext()) throw new DOMException("Aborted", "AbortError");
        return;
    }
    const expectedScope = isEmbeddedRuntime() ? `embedded-workspace-v1:${owner.team.scope}` : owner.team.scope;
    if (owner.team.canvasId !== id || !owner.team.auth.member.active || owner.team.auth.member.role === "viewer"
        || owner.scope !== expectedScope || getActiveUserScope() !== owner.scope || getTeamCanvasSession() !== owner.team
        || owner.namespaceEpoch !== canvasNamespaceEpoch) throw new DOMException("Aborted", "AbortError");
}
