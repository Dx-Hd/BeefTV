import { getResourceBlob, isResourceUrl, ownedResourceIdFromMediaRef, resourceStorageKey } from "@/services/api/resources";
import { getImageBlob } from "@/services/image-storage";

export async function copyImageToSystemClipboard(source: string, storageKey?: string) {
    if (typeof ClipboardItem === "undefined" || !navigator.clipboard?.write) throw new Error("当前浏览器不支持复制图片");
    if (typeof window !== "undefined") window.focus();

    const fetchPNG = async (): Promise<Blob> => {
        let sourceBlob: Blob | null = null;
        if (storageKey) {
            sourceBlob = await getImageBlob(storageKey).catch(() => null);
        }
        if (!sourceBlob) {
            const resourceId = ownedResourceIdFromMediaRef(storageKey, source);
            if (resourceId) {
                sourceBlob = await getResourceBlob(resourceStorageKey(resourceId)).catch(() => null);
            }
        }
        if (!sourceBlob) {
            const response = await fetch(source, { credentials: isResourceUrl(source) ? "include" : "same-origin" });
            if (!response.ok) throw new Error(`图片读取失败（HTTP ${response.status}）`);
            sourceBlob = await response.blob();
        }
        if (!sourceBlob.size) throw new Error("图片内容为空，无法复制");
        return sourceBlob.type === "image/png" ? sourceBlob : await convertClipboardImageToPNG(sourceBlob);
    };

    // 优先尝试将 Promise 直接传给 ClipboardItem（现代浏览器标准），在用户激活手势内立即声明写入，
    // 避免因 fetch / 格式转换耗时导致手势过期或窗口失焦抛出 "Document is not focused" 错误。
    try {
        const item = new ClipboardItem({ "image/png": fetchPNG() });
        await navigator.clipboard.write([item]);
        return;
    } catch {
        // 部分浏览器环境不支持延迟 Promise，回退到先取 Blob 再写入
    }

    const blob = await fetchPNG();
    if (typeof window !== "undefined") window.focus();
    await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
}

export async function convertClipboardImageToPNG(blob: Blob): Promise<Blob> {
    const drawToPng = (source: CanvasImageSource, width: number, height: number) => {
        const canvas = document.createElement("canvas");
        canvas.width = width;
        canvas.height = height;
        const context = canvas.getContext("2d");
        if (!context) throw new Error("当前浏览器无法处理这张图片");
        context.drawImage(source, 0, 0);
        return new Promise<Blob>((resolve, reject) => canvas.toBlob((value) => (value ? resolve(value) : reject(new Error("图片格式转换失败"))), "image/png"));
    };

    if (typeof createImageBitmap === "function") {
        try {
            const bitmap = await createImageBitmap(blob);
            try {
                return await drawToPng(bitmap, bitmap.width, bitmap.height);
            } finally {
                bitmap.close();
            }
        } catch {
            // 部分格式或环境 createImageBitmap 解码失败，回退至 HTMLImageElement 解码
        }
    }

    if (typeof Image === "undefined" || typeof URL?.createObjectURL !== "function") {
        throw new Error("当前浏览器无法转换这张图片的格式");
    }
    const objectUrl = URL.createObjectURL(blob);
    try {
        const image = await new Promise<HTMLImageElement>((resolve, reject) => {
            const element = new Image();
            element.onload = () => resolve(element);
            element.onerror = () => reject(new Error("图片解码失败，无法转换格式"));
            element.src = objectUrl;
        });
        return await drawToPng(image, image.naturalWidth || image.width, image.naturalHeight || image.height);
    } finally {
        URL.revokeObjectURL(objectUrl);
    }
}

type PastePosition = { x: number; y: number };

/**
 * 右键粘贴：画布里复制的节点优先；否则读系统剪贴板里的图片或媒体。
 * 两者都没有时提示读不到内容。
 */
export function pasteCanvasAtPosition(
    position: PastePosition,
    options: {
        shouldPreferCopiedNodes: () => boolean;
        pasteCopiedNodes: (position: PastePosition) => boolean;
        pasteSystemClipboard: (position: PastePosition) => Promise<boolean> | boolean;
        warn: (content: string) => void;
    },
) {
    if (options.shouldPreferCopiedNodes() && options.pasteCopiedNodes(position)) return;
    void (async () => {
        try {
            // 标记写入成功时仍优先系统图片，兼容截图和从外部应用复制的媒体。
            const handled = await options.pasteSystemClipboard(position);
            if (!handled) options.pasteCopiedNodes(position);
        } catch {
            if (!options.pasteCopiedNodes(position)) options.warn("无法读取剪贴板内容");
        }
    })();
}
