import { http } from "@/services/api/request";
import type { ReferenceStorageConfig } from "@/services/desktop-runtime";

export type ReferenceStorageInput = ReferenceStorageConfig & { secretAccessKey: string };

export function getReferenceStorageSettings() {
    return http.get<ReferenceStorageConfig>("/settings/reference-storage");
}

export function saveReferenceStorageSettings(config: ReferenceStorageInput) {
    return http.put<ReferenceStorageConfig>("/settings/reference-storage", config);
}

// The backend uploads, publicly reads and deletes a probe object within a minute.
export function testReferenceStorageSettings() {
    return http.post<{ tested: boolean }>("/settings/reference-storage/test", undefined, { timeout: 70_000 });
}