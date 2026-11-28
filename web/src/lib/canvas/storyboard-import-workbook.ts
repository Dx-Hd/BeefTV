import { unzipSync } from "fflate";

export type StoryboardSheetRow = { number: number; cells: string[] };
export type StoryboardSheet = { name: string; rows: StoryboardSheetRow[] };

const workbookPath = "xl/workbook.xml";
const relationshipsPath = "xl/_rels/workbook.xml.rels";
const sharedStringsPath = "xl/sharedStrings.xml";
const maxArchiveBytes = 24 * 1024 * 1024;
const maxXmlBytes = 48 * 1024 * 1024;

function elements(node: Document | Element, name: string): Element[] {
    return Array.from(node.getElementsByTagNameNS("*", name));
}

function parseXml(bytes: Uint8Array | undefined): Document {
    if (!bytes) throw new Error("Excel 文件缺少必要的工作表数据");
    const source = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    if (/<!\s*(DOCTYPE|ENTITY)\b/i.test(source)) throw new Error("Excel 文件包含不支持的 XML 声明");
    const doc = new DOMParser().parseFromString(source, "application/xml");
    if (elements(doc, "parsererror").length) throw new Error("Excel 工作表 XML 格式错误");
    return doc;
}

function cellText(element: Element | undefined): string {
    if (!element) return "";
    return Array.from(element.children).map(child => {
        if (child.localName === "t") return child.textContent ?? "";
        return child.localName === "r" ? elements(child, "t")[0]?.textContent ?? "" : "";
    }).join("").replace(/_x([0-9a-f]{4})_/gi, (_, hex: string) => String.fromCharCode(Number.parseInt(hex, 16)));
}

function readRows(doc: Document, shared: string[]): StoryboardSheetRow[] {
    return elements(doc, "row").map((row, index) => {
        const cells: string[] = [];
        let column = 0;
        for (const cell of Array.from(row.children)) {
            if (cell.localName !== "c") continue;
            const ref = /^([A-Z]{1,3})\d+$/.exec(cell.getAttribute("r") ?? "");
            if (ref) column = Array.from(ref[1]).reduce((position, char) => position * 26 + char.charCodeAt(0) - 64, 0) - 1;
            const type = cell.getAttribute("t");
            const value = elements(cell, "v")[0]?.textContent ?? "";
            if (type === "inlineStr") cells[column] = cellText(elements(cell, "is")[0]);
            else if (type === "s") cells[column] = value ? shared[Number(value)] ?? "" : "";
            else if (type !== "e") cells[column] = value;
            column++;
        }
        return { number: Number(row.getAttribute("r")) || index + 1, cells };
    });
}

export async function readStoryboardWorkbook(file: File): Promise<StoryboardSheet[]> {
    if (!file.name.toLowerCase().endsWith(".xlsx")) throw new Error("请选择 .xlsx 工作簿");
    if (file.size > maxArchiveBytes) throw new Error("Excel 文件超过 24 MB，请只保留要导入的分镜和素材工作表");
    const input = new Uint8Array(await file.arrayBuffer());
    let totalXmlBytes = 0;
    const entries = unzipSync(input, {
        filter: entry => {
            const wanted = [workbookPath, relationshipsPath, sharedStringsPath].includes(entry.name)
                || (entry.name.startsWith("xl/") && entry.name.endsWith(".xml") && !entry.name.includes("/drawings/"));
            if (!wanted) return false;
            totalXmlBytes += entry.originalSize;
            if (totalXmlBytes > maxXmlBytes) throw new Error("Excel 工作表数据超过 48 MB，请按集拆分后导入");
            return true;
        },
    });
    const workbook = parseXml(entries[workbookPath]);
    const relationships = parseXml(entries[relationshipsPath]);
    const sheetPaths = new Map(elements(relationships, "Relationship")
        .filter(item => item.getAttribute("Type")?.endsWith("/worksheet") && item.getAttribute("TargetMode") !== "External")
        .map(item => {
            const target = new URL(item.getAttribute("Target") || "", "https://workbook.invalid/" + workbookPath);
            return [item.getAttribute("Id"), target.origin === "https://workbook.invalid" ? decodeURIComponent(target.pathname.slice(1)) : ""];
        }));
    const shared = entries[sharedStringsPath] ? elements(parseXml(entries[sharedStringsPath]), "si").map(cellText) : [];
    return elements(workbook, "sheet").flatMap(sheet => {
        const relationship = Array.from(sheet.attributes).find(attribute => attribute.localName === "id");
        const path = sheetPaths.get(relationship?.value ?? "");
        return path ? [{ name: sheet.getAttribute("name") ?? "", rows: readRows(parseXml(entries[path]), shared) }] : [];
    });
}
