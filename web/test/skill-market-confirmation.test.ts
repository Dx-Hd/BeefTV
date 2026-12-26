import { afterEach, expect, test } from "bun:test";
import { apiClient } from "../src/services/api/request";
import { resetAgentUiSession } from "../src/services/api/agent-assistant";
import {
    disconnectMarketAuthorization, getMarketAuthorization, listPublishPlans,
    preparePublication, refreshPublication, startMarketAuthorization, submitPublication, uploadPublication,
    type PublishPlan, type SkillMetadata,
} from "../src/services/api/skill-market";

const previous = apiClient.defaults.adapter;
afterEach(() => {
    apiClient.defaults.adapter = previous;
    resetAgentUiSession();
});

test("market writes use the UI ticket, separate confirmations, and never replay uncertain writes", async () => {
    const calls: Array<{ path: string; data: unknown; ticket: unknown; timeout?: number }> = [];
    const metadata: SkillMetadata = { name: "演示", description: "简介", versionLabel: "1", license: "MIT", sourceUrl: "", requirements: [], showcase: [] };
    const draft: PublishPlan = { planId: "plan-1", skillId: "local", versionId: "v1", archiveSha256: "hash", instruction: "test", metadata, files: [], status: "awaiting_upload_confirmation", createdAt: "" };
    let rejectSubmission = true;
    apiClient.defaults.adapter = async config => {
        const path = config.url || "";
        const body = typeof config.data === "string" ? JSON.parse(config.data) : config.data;
        calls.push({ path, data: body, ticket: config.headers.get("X-Beeftv-Ui-Session"), timeout: config.timeout });
        if (rejectSubmission && path.endsWith("/submit")) throw new Error("mock network failure");
        const data = path === "/assistant/ui-session" ? { token: "ui-ticket", expiresAt: new Date(Date.now() + 360_000).toISOString() } : draft;
        return { status: 200, statusText: "OK", headers: {}, config, data: { code: 0, msg: "ok", data } };
    };

    await getMarketAuthorization();
    await listPublishPlans();
    expect(calls.every(call => !call.ticket)).toBe(true);
    await startMarketAuthorization();
    await preparePublication(draft.skillId, metadata, { publicationTarget: "new" });
    await uploadPublication(draft);
    expect(calls.at(-1)?.data).toEqual({ confirmed: true, archiveSha256: draft.archiveSha256 });
    expect(calls.at(-1)?.timeout).toBeGreaterThan(45_000);
    await expect(submitPublication(draft)).rejects.toThrow("公开预览");
    expect(calls.filter(call => call.path.endsWith("/submit"))).toHaveLength(0);
    await refreshPublication(draft.planId);
    const reviewed = { ...draft, status: "awaiting_submit_confirmation", preview: { revision: 3, previewDigest: "new-proof", metadata, files: [], author: "sample", warnings: [] } };
    await expect(submitPublication(reviewed)).rejects.toThrow();
    expect(calls.filter(call => call.path.endsWith("/submit"))).toHaveLength(1);
    rejectSubmission = false;
    await submitPublication(reviewed);
    expect(calls.at(-1)?.data).toEqual({ confirmed: true, revision: 3, previewDigest: "new-proof" });
    await disconnectMarketAuthorization();
    expect(calls.filter(call => call.path === "/assistant/ui-session")).toHaveLength(1);
    expect(calls.slice(3).every(call => call.ticket === "ui-ticket")).toBe(true);
});
