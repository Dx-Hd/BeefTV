import type { StoryboardSheet, StoryboardSheetRow } from "./storyboard-import-workbook";

const headers = {
    episode: ["集", "集号", "集数", "剧集", "episode"],
    part: ["part", "part编号", "part号", "分段", "分段编号", "段号"],
    shots: ["原镜号", "原镜号范围", "制作原镜号", "制作原镜号范围", "制作镜号", "制作镜号范围", "镜号范围", "镜号", "覆盖镜号", "分镜号"],
    duration: ["时长", "时长(秒)", "时长(s)", "part时长", "part时长(秒)", "建议时长", "计划时长", "计划时长(秒)", "分镜时长"],
    output: ["输出时长", "输出时长(秒)", "视频输出时长", "生成时长", "生成时长(秒)"],
    prompt: ["提示词", "视频提示词", "逐part提示词", "原提示词", "完整提示词", "seedance提示词", "seedance中文提示词"],
    dialogue: ["台词", "对白", "台词/声音/剪辑点", "台词／声音／剪辑点"],
    plot: ["画面描述", "画面内容", "画面与动作", "剧情"],
    assets: ["资产编号", "素材编号", "参考资产", "参考资产编号", "参考图编号", "参考素材编号", "关联素材", "所需资产"],
    assetId: ["assetid", "素材id", "云端素材id"],
    resourceId: ["resourceid", "资源id", "云端资源id"],
    assetName: ["资产名称", "素材名称", "名称"],
    assetStatus: ["匹配状态", "绑定状态", "入库状态", "状态", "指定状态"],
} satisfies Record<string, string[]>;

type Header = keyof typeof headers;
type HeaderPositions = Record<Header, number>;

export type StoryboardImportPart = {
    part: string;
    shots: string;
    duration: number;
    outputDuration?: number;
    prompt: string;
    dialogue: string;
    plot: string;
    codes: string[];
};

export type StoryboardImportEpisode = { key: string; label: string; rows: StoryboardSheetRow[] };
export type StoryboardImportSheet = { name: string; positions: HeaderPositions; episodes: StoryboardImportEpisode[] };

export type StoryboardImportAsset = {
    episode: string;
    part: string;
    code: string;
    name: string;
    assetId: string;
    resourceId: string;
    pending: boolean;
};

function normalized(value: string) {
    return value.normalize("NFKC").toLowerCase().replace(/\s+/g, "");
}

function locateHeaders(sheet: StoryboardSheet, required: Header[]) {
    for (const [index, row] of sheet.rows.slice(0, 30).entries()) {
        const columns = row.cells.map(value => normalized(value ?? ""));
        const positions = Object.fromEntries(Object.entries(headers).map(([key, synonyms]) =>
            [key, columns.findIndex(cell => synonyms.some(synonym => normalized(synonym) === cell))],
        )) as HeaderPositions;
        if (required.every(key => positions[key] >= 0)) return { positions, rows: sheet.rows.slice(index + 1) };
    }
}

function cell(row: StoryboardSheetRow, positions: HeaderPositions, key: Header) {
    return row.cells[positions[key]] ?? "";
}

function episodeNumber(value: string) {
    const text = normalized(value);
    const match = /^(?:第|ep(?:isode)?)?0*(\d+)(?:集)?$/.exec(text) ?? /第0*(\d+)集/.exec(text);
    return match ? String(Number(match[1])) : text;
}

export function normalizeStoryboardPart(value: string) {
    const text = value.normalize("NFKC").trim();
    const match = /^(?:PART|P)?\s*0*(\d+)(?=$|[\s(:·])/i.exec(text);
    return match ? "PART" + match[1].padStart(2, "0") : text.toUpperCase();
}

export function storyboardAssetCodes(value: string) {
    const codes = value.normalize("NFKC").toUpperCase().match(/(?<![A-Z0-9_-])[A-Z]+\d+[A-Z0-9]*(?:[-_][A-Z0-9]+)*(?![A-Z0-9_-])/g) ?? [];
    return [...new Set(codes)];
}

export function findStoryboardImportSheets(sheets: StoryboardSheet[]): StoryboardImportSheet[] {
    return sheets.flatMap(sheet => {
        const block = locateHeaders(sheet, ["part", "shots", "duration", "prompt"]);
        if (!block) return [];
        const { positions } = block;
        const defaultEpisode = /第(\d+)集/.exec(sheet.name)?.[1] ?? "";
        let currentEpisode = defaultEpisode;
        const episodes = new Map<string, StoryboardImportEpisode>();
        for (const row of block.rows) {
            currentEpisode = cell(row, positions, "episode").trim() || currentEpisode;
            if (!cell(row, positions, "part").trim()) continue;
            const key = episodeNumber(currentEpisode);
            const label = /^\d+$/.test(key) ? "第" + key.padStart(2, "0") + "集" : currentEpisode || sheet.name;
            const episode = episodes.get(key) ?? { key, label, rows: [] };
            episode.rows.push(row);
            episodes.set(key, episode);
        }
        return episodes.size ? [{ name: sheet.name, positions, episodes: Array.from(episodes.values()) }] : [];
    });
}

function seconds(value: string, field: string, context: string) {
    const text = normalized(value).replace(/(?:秒|s)$/, "");
    const n = Number(text);
    if (!/^\d+(?:\.\d+)?$/.test(text) || n < 1 || n > 60) {
        throw new Error(context + "的" + field + "须为 1–60 秒的单个数字");
    }
    return n;
}

export function readStoryboardImportParts(sheet: StoryboardImportSheet, episode: StoryboardImportEpisode): StoryboardImportPart[] {
    const seen = new Set<string>();
    return episode.rows.map(row => {
        const read = (key: Header) => cell(row, sheet.positions, key);
        const part = normalizeStoryboardPart(read("part"));
        const context = sheet.name + " 第 " + row.number + " 行（" + part + "）";
        if (seen.has(part)) throw new Error(context + "重复，请为每个 PART 保留一行完整提示词");
        seen.add(part);
        if (!read("shots").trim() || !read("prompt").trim()) throw new Error(context + "缺少原镜号或完整提示词");
        return {
            part, shots: read("shots"), duration: seconds(read("duration"), "分镜时长", context),
            ...(read("output").trim() ? { outputDuration: seconds(read("output"), "输出时长", context) } : {}),
            prompt: read("prompt"), dialogue: read("dialogue"), plot: read("plot"), codes: storyboardAssetCodes(read("assets")),
        };
    });
}

export function readStoryboardImportAssets(sheets: StoryboardSheet[]): StoryboardImportAsset[] {
    return sheets.flatMap(sheet => {
        const block = locateHeaders(sheet, ["assets"]);
        if (!block) return [];
        const { positions } = block;
        const haveIdentity = positions.assetId >= 0 || positions.resourceId >= 0 || positions.assetName >= 0;
        if (!haveIdentity && positions.part < 0) return [];
        let currentEpisode = /第(\d+)集/.exec(sheet.name)?.[1] ?? "";
        let currentPart = "";
        return block.rows.flatMap(row => {
            const read = (key: Header) => cell(row, positions, key).trim();
            const episode = episodeNumber(read("episode"));
            if (episode && episode !== currentEpisode) {
                currentEpisode = episode;
                currentPart = "";
            }
            currentPart = normalizeStoryboardPart(read("part")) || currentPart;
            const codes = storyboardAssetCodes(read("assets"));
            const assetId = read("assetId");
            const resourceId = read("resourceId");
            if (codes.length !== 1 && (assetId || resourceId)) {
                throw new Error(sheet.name + " 第 " + row.number + " 行的素材 ID 必须对应一个资产编号");
            }
            return codes.map(code => ({
                episode: currentEpisode, part: currentPart, code, name: read("assetName"), assetId, resourceId,
                pending: /待确认|待选|候选|不绑定|仅出声|画外声|无对应|没有对应|状态未定/.test(read("assetStatus")),
            }));
        });
    });
}
