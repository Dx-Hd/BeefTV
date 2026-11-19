import { isEmbeddedRuntime } from "@/lib/embedded-runtime";
import { getActiveUserScope, onStorageNamespaceChange } from "@/lib/user-scope";
import { getTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

export type ArtCritiqueOwner = { session: TeamCanvasSession; scope: string; epoch: number };

let namespaceEpoch = 0;
onStorageNamespaceChange(() => { namespaceEpoch += 1; });

export function captureArtCritiqueOwner(session: TeamCanvasSession): ArtCritiqueOwner {
    const owner = { session, scope: getActiveUserScope(), epoch: namespaceEpoch };
    assertArtCritiqueOwner(owner);
    return owner;
}

export function assertArtCritiqueOwner(owner: ArtCritiqueOwner) {
    const expected = isEmbeddedRuntime() ? `embedded-workspace-v1:${owner.session.scope}` : owner.session.scope;
    if (getTeamCanvasSession() !== owner.session || owner.scope !== expected || getActiveUserScope() !== owner.scope || namespaceEpoch !== owner.epoch || !owner.session.auth.member.active) {
        throw new DOMException("批改已停止或团队会话已切换", "AbortError");
    }
}
