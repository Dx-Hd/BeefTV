import { expect, test } from "bun:test";

import { apiClient, personalResourceUrl } from "@/services/api/request";
import { listAddedSkills, skillFileRawURL } from "@/services/api/skills";

test("skill preview binds the raw file to this page without sharing account identifiers with external hosts", () => {
    const prevWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
    const prevDocument = Object.getOwnPropertyDescriptor(globalThis, "document");
    try {
        Object.defineProperty(globalThis, "window", { configurable: true, value: { location: new URL("https://studio.invalid/skills") } });
        Object.defineProperty(globalThis, "document", { configurable: true, value: { querySelector: () => ({ content: "site-user" }) } });
        const raw = new URL(skillFileRawURL("s1", "说明/a + b.png"), window.location.href);
        expect(raw.pathname).toBe("/api/skills/s1/file/raw");
        expect(raw.searchParams.get("path")).toBe("说明/a + b.png");
        expect(raw.searchParams.get("account")).toBe("site-user");
        for (const url of ["https://other.invalid/api/skills/s1/file/raw", "/api/skills/s1/files", "/api/skills/s1/file/raw/child"]) {
            expect(personalResourceUrl(url)).toBe(url);
        }
    } finally {
        if (prevWindow) Object.defineProperty(globalThis, "window", prevWindow);
        else Reflect.deleteProperty(globalThis, "window");
        if (prevDocument) Object.defineProperty(globalThis, "document", prevDocument);
        else Reflect.deleteProperty(globalThis, "document");
    }
});

test("added Skills retries a transient backend proxy failure", async () => {
    const original = apiClient.request;
    let attempts = 0;
    apiClient.request = (async () => {
        attempts += 1;
        if (attempts === 1) {
            throw {
                isAxiosError: true,
                message: "Request failed with status code 502",
                response: { status: 502, data: "Bad Gateway", headers: {} },
            };
        }
        return { data: { code: 0, data: { skills: [] }, msg: "ok" }, status: 200, headers: {} };
    }) as typeof apiClient.request;

    try {
        await expect(listAddedSkills()).resolves.toEqual({ skills: [] });
        expect(attempts).toBe(2);
    } finally {
        apiClient.request = original;
    }
});
