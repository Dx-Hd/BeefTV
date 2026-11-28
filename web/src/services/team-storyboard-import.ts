import { buildStoryboardImportDocument, type StoryboardDocumentPart, type StoryboardImportDocument, type StoryboardReferenceImage, type StoryboardVideoSettings } from "@/lib/canvas/storyboard-import-document";
import { resourceIdFromStorageKey, teamResourceFileUrl } from "@/lib/resource-reference";
import type { StoryboardImportAsset, StoryboardImportPart } from "@/lib/canvas/storyboard-import";
import { apiBaseURL, ApiError, http } from "@/services/api/request";
import {
    assignTeamCanvasProject, createTeamAsset, readTeamMedia, teamAsset, teamAssets, teamCanvas, teamMedia, teamProjects, uploadTeamMedia,
    type TeamAsset, type TeamCanvas, type TeamMedia,
} from "@/services/api/team-member";
import { requireCurrentTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";

type ReferenceMatch =
    | { code: string; image: StoryboardReferenceImage }
    | { code: string; file: File; candidates: StoryboardReferenceImage[] }
    | { code: string; issue: string };
type PreparedPart = { part: StoryboardImportPart; references: ReferenceMatch[] };

export type TeamStoryboardImportPlan = {
    parts: PreparedPart[];
    projectId: string;
    title: string;
    settings: StoryboardVideoSettings;
};

function imageFromAsset(asset: TeamAsset, media?: TeamMedia): StoryboardReferenceImage | undefined {
    const resourceId = resourceIdFromStorageKey(asset.data?.storageKey);
    if (asset.kind !== "image" || !asset.id || !resourceId) return;
    if (media && (media.id !== resourceId || media.kind !== "image")) return;
    return {
        assetId: asset.id, resourceId, title: asset.title,
        width: media?.width || asset.data?.width,
        height: media?.height || asset.data?.height,
        mimeType: media?.mimeType || asset.data?.mimeType,
    };
}

function matchingName(value: string) {
    return value.trim().normalize("NFKC").replace(/\.[A-Za-z0-9]{2,6}$/, "").toUpperCase();
}

export function matchStoryboardImportReferences(
    parts: StoryboardImportPart[],
    episode: string,
    records: StoryboardImportAsset[],
    assets: TeamAsset[],
    media: TeamMedia[],
    files: File[],
): PreparedPart[] {
    const resources = new Map(media.map(item => [item.id, item]));
    const images = assets.flatMap(asset => {
        const info = resources.get(resourceIdFromStorageKey(asset.data?.storageKey));
        const image = info && imageFromAsset(asset, info);
        return image ? [image] : [];
    });
    const selected = records.filter(record => !record.episode || record.episode === episode);
    return parts.map(part => {
        const explicit = selected.filter(record => record.part === part.part);
        const codes = Array.from(new Set(explicit.length ? explicit.map(record => record.code) : part.codes));
        const references = codes.map((code): ReferenceMatch => {
            const scoped = explicit.filter(record => record.code === code);
            const unscoped = selected.filter(record => record.code === code && !record.part);
            const rules = scoped.length ? scoped : unscoped;
            if (rules.some(record => record.pending)) return { code, issue: "待确认" };
            const specific = rules.filter(record => record.assetId || record.resourceId);
            const identities = specific.length ? specific : unscoped.filter(record => record.assetId || record.resourceId);
            if (identities.length) {
                const matched = images.filter(image => identities.every(record =>
                    (!record.assetId || record.assetId === image.assetId) && (!record.resourceId || record.resourceId === image.resourceId)));
                return matched.length === 1 ? { code, image: matched[0] } : { code, issue: "素材 ID 与当前团队库不符或不唯一" };
            }
            const picked = files.filter(file => matchingName(file.name) === code);
            if (picked.length > 1) return { code, issue: "有多个同编号文件" };
            const named = images.filter(image => matchingName(image.title) === code);
            if (picked.length === 1) return { code, file: picked[0], candidates: named };
            if (named.length === 1) return { code, image: named[0] };
            return { code, issue: named.length ? "团队库有多个同编号素材" : "缺少素材" };
        });
        return { part, references };
    });
}

export async function prepareTeamStoryboardImport(
    session: TeamCanvasSession,
    input: { parts: StoryboardImportPart[]; episode: string; records: StoryboardImportAsset[]; files: File[]; projectId: string; title: string; settings: StoryboardVideoSettings },
    signal: AbortSignal,
): Promise<TeamStoryboardImportPlan> {
    requireCurrentTeamCanvasSession(session);
    signal.throwIfAborted();
    const token = session.auth.session;
    const [assets, media, projects] = await Promise.all([
        teamAssets(token, signal), teamMedia(token, signal), input.projectId ? teamProjects(token, signal) : Promise.resolve([]),
    ]);
    requireCurrentTeamCanvasSession(session);
    signal.throwIfAborted();
    if (input.projectId && !projects.some(project => project.id === input.projectId && project.status === "active")) {
        throw new Error("当前项目已不可用，请重新打开目标项目的画布");
    }
    const parts = matchStoryboardImportReferences(input.parts, input.episode, input.records, assets, media, input.files);
    const resolvedFiles = new Map<File, ReferenceMatch>();
    for (const part of parts) {
        for (const [index, reference] of part.references.entries()) {
            if (!("file" in reference) || !reference.candidates.length) continue;
            let resolved = resolvedFiles.get(reference.file);
            if (!resolved) {
                const hash = await digest(await reference.file.arrayBuffer());
                const matching: StoryboardReferenceImage[] = [];
                for (const candidate of reference.candidates) {
                    const blob = await readTeamMedia(token, candidate.resourceId, signal);
                    if (await digest(await blob.arrayBuffer()) === hash) matching.push(candidate);
                }
                resolved = matching.length === 1 ? { code: reference.code, image: matching[0] } : {
                    code: reference.code, issue: matching.length ? "团队库已有多份相同图片" : "同编号团队图片与所选文件不一致",
                };
                resolvedFiles.set(reference.file, resolved);
            }
            part.references[index] = resolved;
        }
    }
    requireCurrentTeamCanvasSession(session);
    signal.throwIfAborted();
    return {
        parts,
        title: input.title,
        projectId: input.projectId,
        settings: input.settings,
    };
}

async function digest(bytes: ArrayBuffer) {
    return Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), item => item.toString(16).padStart(2, "0")).join("");
}

async function getIfPresent<T>(read: () => Promise<T>) {
    try {
        return await read();
    } catch (error) {
        if (error instanceof ApiError && error.status === 404) return undefined;
        throw error;
    }
}

async function uploadStoryboardImage(
    session: TeamCanvasSession, code: string, file: File, signal: AbortSignal,
): Promise<StoryboardReferenceImage> {
    const content = await digest(await file.arrayBuffer());
    const identity = await digest(new TextEncoder().encode(JSON.stringify([session.auth.member.teamId, code, file.name, content])).buffer);
    const assetId = "sbi-" + identity.slice(0, 32);
    const token = session.auth.session;
    requireCurrentTeamCanvasSession(session);
    signal.throwIfAborted();
    const media = await uploadTeamMedia(token, file, "storyboard-" + identity.slice(0, 40), signal);
    if (!media?.id || media.kind !== "image") throw new Error(code + "的图片上传回执无效");
    const read = () => teamAsset(token, assetId, signal);
    const existing = await getIfPresent(read);
    if (!existing) {
        try {
            const fileUrl = teamResourceFileUrl(media.id, apiBaseURL);
            await createTeamAsset(token, {
                id: assetId, kind: "image", title: file.name, coverUrl: fileUrl, tags: [],
                data: { storageKey: "resource:" + media.id, dataUrl: fileUrl, width: media.width, height: media.height, bytes: media.size, mimeType: media.mimeType },
            }, signal);
        } catch (error) {
            if (!(error instanceof ApiError) || error.status !== 409) throw error;
        }
    }
    const saved = imageFromAsset(existing ?? await read(), media);
    if (!saved || saved.assetId !== assetId) throw new Error(code + "的图片与团队素材登记不一致");
    return saved;
}

function verifyNewCanvas(saved: TeamCanvas, expected: StoryboardImportDocument) {
    const read = new Map(saved.nodes?.map(node => [node.id, node]) ?? []);
    const expectedEdges = expected.connections.map(edge => [edge.fromNodeId, edge.toNodeId, edge.fromHandleId, edge.relation, edge.storyboardRowId]);
    const savedEdges = saved.connections?.map(edge => [edge.fromNodeId, edge.toNodeId, edge.fromHandleId, edge.relation, edge.storyboardRowId]);
    const complete = saved.title === expected.title && read.size === expected.nodes.length && expected.nodes.every(node => {
        const actual = read.get(node.id);
        if (!actual || actual.type !== node.type) return false;
        const wanted = node.metadata;
        const received = actual.metadata;
        if (node.type === "image") return wanted?.assetId === received?.assetId && wanted?.storageKey === received?.storageKey;
        if (node.type === "video") return wanted?.prompt === received?.prompt && wanted?.composerContent === received?.composerContent
            && wanted?.seconds === received?.seconds && wanted?.model === received?.model && wanted?.size === received?.size && wanted?.vquality === received?.vquality;
        const wantedRows = wanted?.storyboard?.rows ?? [];
        const receivedRows = received?.storyboard?.rows ?? [];
        return wantedRows.length === receivedRows.length && wantedRows.every((row, index) => {
            const other = receivedRows[index];
            return other.id === row.id && other.sourcePart === row.sourcePart && other.sourceShotNumbers === row.sourceShotNumbers
                && other.videoMotionPrompt === row.videoMotionPrompt && other.dialogue === row.dialogue && other.plotDescription === row.plotDescription
                && other.durationSeconds === row.durationSeconds && other.videoNodeId === row.videoNodeId
                && other.assetBindings.map(binding => binding.nodeId).join(",") === row.assetBindings.map(binding => binding.nodeId).join(",");
        });
    });
    if (!complete || JSON.stringify(expectedEdges) !== JSON.stringify(savedEdges)) throw new Error("画布已保存，但回读未通过，请核对画布后重试");
}

export async function submitTeamStoryboardImport(session: TeamCanvasSession, plan: TeamStoryboardImportPlan, signal: AbortSignal) {
    requireCurrentTeamCanvasSession(session);
    signal.throwIfAborted();
    const token = session.auth.session;
    const uploaded = new Map<File, StoryboardReferenceImage>();
    const parts: StoryboardDocumentPart[] = [];
    for (const { part, references } of plan.parts) {
        const images = new Map<string, StoryboardReferenceImage>();
        for (const reference of references) {
            signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            if ("issue" in reference) continue;
            let image = "image" in reference ? reference.image : uploaded.get(reference.file);
            if (!image && "file" in reference) {
                image = await uploadStoryboardImage(session, reference.code, reference.file, signal);
                uploaded.set(reference.file, image);
            }
            if (image) images.set(image.assetId, image);
        }
        parts.push({ ...part, images: Array.from(images.values()) });
    }
    const identity = [session.auth.member.teamId, plan.projectId, plan.title, plan.settings,
        parts.map(part => ({ ...part, images: part.images.map(image => [image.assetId, image.resourceId]) }))];
    const hash = await digest(new TextEncoder().encode(JSON.stringify(identity)).buffer);
    const id = "sbi-" + hash.slice(0, 32);
    const read = () => teamCanvas(token, id, signal);
    let saved = await getIfPresent(read);
    const existed = Boolean(saved);
    if (!saved) {
        const expected = buildStoryboardImportDocument(id, plan.title, parts, plan.settings);
        try {
            signal.throwIfAborted();
            requireCurrentTeamCanvasSession(session);
            await http.post("/team/canvases", { document: expected }, { headers: { Authorization: "Bearer " + token }, signal });
        } catch (error) {
            signal.throwIfAborted();
            saved = await getIfPresent(read);
            if (!saved) throw error;
        }
        saved ??= await read();
        verifyNewCanvas(saved, expected);
    }
    requireCurrentTeamCanvasSession(session);
    signal.throwIfAborted();
    if (saved.id !== id || !saved.revision || saved.revision < 1 || !Number.isSafeInteger(saved.revision)) throw new Error("画布保存回执无效");
    if ((saved.projectId ?? "") !== plan.projectId) {
        if (saved.projectId || !plan.projectId) throw new Error("已导入画布的项目归属已变更，请在团队页面核对");
        try {
            await assignTeamCanvasProject(token, id, plan.projectId, saved.revision, signal);
        } catch (error) {
            const recovered = await read();
            if (recovered.projectId !== plan.projectId) throw error;
        }
        saved = await read();
        if (saved.projectId !== plan.projectId) throw new Error("画布已创建，项目归属尚未确认，请重试");
    }
    return { id, existed };
}
