import { Typography } from "antd";
import { MediaPreview } from "@/components/media-preview";
import type { GenerationTask } from "@/services/api/task-center";
import { resourceFileUrl, resolveResourceUrl } from "@/services/api/resources";

export function TaskResultMedia({ task }: { task: GenerationTask }) {
    const stored = (task.outputs ?? []).flatMap((output) => (output.resourceId ? [{ url: resourceFileUrl(output.resourceId), kind: output.mediaType }] : []));
    const urls = stored.length
        ? stored
        : resultMediaUrls(task.resultJson).map((url) => ({
              url,
              kind: task.type.includes("audio") || url.startsWith("data:audio/") ? "audio" : isVideoResult(url, task.type) ? "video" : "image",
          }));
    if (!urls.length) return null;
    return (
        <div>
            <Typography.Text strong>生成结果</Typography.Text>
            <div className="mt-2 grid max-h-[360px] grid-cols-2 gap-2 overflow-auto rounded-lg bg-stone-950 p-2 md:grid-cols-3">
                {urls.map(({ url, kind }, index) => {
                    const isVideo = kind === "video";
                    if (kind === "audio") return <audio key={url} controls src={url} aria-label={`音频结果 ${index + 1}`} />;
                    return (
                        <MediaPreview
                            key={`${url}-${index}`}
                            src={url}
                            kind={isVideo ? "video" : "image"}
                            alt={`生成结果 ${index + 1}`}
                            controls={isVideo}
                            className={isVideo ? "task-result-media is-video" : "task-result-media"}
                            fallbackClassName={isVideo ? "task-result-media is-video" : "task-result-media"}
                        />
                    );
                })}
            </div>
        </div>
    );
}

function resultMediaUrls(value?: string) {
    if (!value) return [];
    let parsed: unknown;
    try {
        parsed = JSON.parse(value);
    } catch {
        parsed = value;
    }
    const urls: string[] = [];
    const visit = (item: unknown, key = "") => {
        if (typeof item === "string") {
            const isInlineMedia = /^(data:image\/|data:video\/|data:audio\/)/.test(item);
            const isMediaPath = /\.(png|jpe?g|webp|gif|avif|mp4|webm|mov|mp3|wav|m4a)(?:$|\?)/i.test(item);
            const isNamedMediaUrl = /^(https?:|blob:)/.test(item) && /(url|image|video|result|output|media)/i.test(key);
            if ((isInlineMedia || isMediaPath || isNamedMediaUrl) && !urls.includes(item)) urls.push(item);
            return;
        }
        if (Array.isArray(item)) return item.forEach((value) => visit(value, key));
        if (item && typeof item === "object") {
            const media = item as { storageKey?: unknown; url?: unknown; dataUrl?: unknown };
            if (typeof media.storageKey === "string" && media.storageKey.startsWith("resource:")) {
                const url = resolveResourceUrl(media.storageKey);
                if (url && !urls.includes(url)) urls.push(url);
                return;
            }
            Object.entries(item).forEach(([field, value]) => visit(value, field));
        }
    };
    visit(parsed);
    return urls.slice(0, 12);
}

function isVideoResult(value: string, taskType: string) {
    return value.startsWith("data:video/") || /\.(mp4|webm|mov)(?:$|\?)/i.test(value) || taskType.includes("video");
}
