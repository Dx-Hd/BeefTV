import type { ModelCapabilityConfig } from "@/lib/model-capabilities";
import type { ModelProtocol } from "@/lib/model-protocols";
import { http, personalAccountId } from "@/services/api/request";
import type { WorkspaceCapabilityContract } from "@/services/workspace-mode";
import type { AiConfig } from "@/stores/use-config-store";
import type { FeatureAvailability, LocalUser, RuntimeLimits } from "@/stores/use-user-store";

export type ModelCapabilityDraftInput = {
    capability?: string;
    category?: string;
    type?: string;
    protocol?: ModelProtocol | string;
    interfaceType?: ModelProtocol | string;
    model: string;
    baseUrl?: string;
    channelId?: string;
    videoCapabilitiesVersion?: string;
    capabilityConfig?: ModelCapabilityConfig;
};

export function normalizeModelCapabilityDraft(draft: ModelCapabilityDraftInput) {
    return http.post<ModelCapabilityConfig & { capabilityConfig?: ModelCapabilityConfig }>("/workspace/model-config/capability", draft);
}

export type LocalWorkspace = {
    id: string;
    name: string;
    owner: "local";
    storage: "sqlite";
};

export type WorkspaceBootstrapPayload = {
    contractVersion: number;
    profile: "local";
    capabilities: WorkspaceCapabilityContract["capabilities"];
    user: LocalUser;
    workspace: LocalWorkspace;
    storageMode: "local";
    runtimeLimits?: RuntimeLimits;
    features?: FeatureAvailability;
};

// 托管页需要先选定持久化命名空间，再挂载 React。只在这两个阶段之间传递一次原始响应。
let startup: { account: string; payload: WorkspaceBootstrapPayload } | undefined;

export async function getWorkspaceBootstrap(phase: "scope" | "hydrate" | "refresh" = "refresh") {
    const account = personalAccountId();
    const early = startup;
    startup = undefined;
    if (phase === "hydrate" && account && early?.account === account) return early.payload;
    const payload = await http.get<WorkspaceBootstrapPayload>("/workspace/bootstrap");
    if (phase === "scope" && account) startup = { account, payload };
    return payload;
}

export function getLocalModelConfig() {
	return http.get<LocalModelConfigPayload>("/workspace/model-config");
}

export type LocalModelConfigPayload = {
	config: AiConfig;
	revision: number;
	health: "ready" | "default" | "migrated" | "recovered";
	source: "builtin+local";
};

export function saveLocalModelConfig(config: AiConfig, expectedRevision: number) {
	return http.put<{ saved: boolean; revision: number }>("/workspace/model-config", { config, expectedRevision });
}
