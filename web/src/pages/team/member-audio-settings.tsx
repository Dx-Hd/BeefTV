import { InputNumber, Select } from "antd";
import type { TeamAudioPointRate } from "@/services/api/team-member";
import type { CanvasNodeData } from "@/types/canvas";

function normalizedAudioNumber(value: string | undefined, fallback: string): string | undefined {
    const text = (value ?? fallback).trim();
    if (!/^-?\d+(?:\.\d+)?$/.test(text)) return undefined;
    const negative = text.startsWith("-");
    const [whole, fraction = ""] = (negative ? text.slice(1) : text).split(".");
    const integer = whole.replace(/^0+/, "") || "0";
    const decimal = fraction.replace(/0+$/, "");
    const result = decimal ? `${integer}.${decimal}` : integer;
    return negative && result !== "0" ? `-${result}` : result;
}

export function teamAudioPointsPerThousand(node: CanvasNodeData, rate: TeamAudioPointRate | undefined, referenceCount: number): number | undefined {
    if (!rate) return undefined;
    const speed = normalizedAudioNumber(node.metadata?.audioSpeed, "1");
    const pitch = normalizedAudioNumber(node.metadata?.audioPitch, "0");
    const volume = normalizedAudioNumber(node.metadata?.audioVolume, "1");
    if (!speed || !pitch || !volume || speed === "0" || speed.startsWith("-") || volume.startsWith("-")) return undefined;
    if (speed === "1" && pitch === "0" && volume === "1" && referenceCount === 0) return rate.pointsPerThousand;
    return rate.advancedRates?.find(item => item.audioSpeed === speed && item.audioPitch === pitch && item.audioVolume === volume && item.referenceAudios === referenceCount)?.pointsPerThousand;
}

export function TeamAudioSettings({ node, rate, audios, references, onParameters, onReferences }: {
    node: CanvasNodeData;
    rate: TeamAudioPointRate | undefined;
    audios: CanvasNodeData[];
    references: string[];
    onParameters: (patch: { audioSpeed?: string; audioPitch?: string; audioVolume?: string }) => void;
    onReferences: (ids: string[]) => void;
}) {
    const advanced = rate?.advancedRates || [];
    const fields = [
        { key: "audioSpeed", label: "语速", fallback: "1" },
        { key: "audioPitch", label: "音高", fallback: "0" },
        { key: "audioVolume", label: "音量", fallback: "1" },
    ] as const;
    return <>
        {advanced.length ? <div className="team-member-actions">{fields.map(field => <label key={field.key}>{field.label}<InputNumber stringMode step="0.1" aria-label={`${field.label} ${node.id}`} value={node.metadata?.[field.key] ?? field.fallback} onChange={value => onParameters({ [field.key]: value ?? "" })} /></label>)}</div> : null}
        {audios.length && (references.length || advanced.some(item => item.referenceAudios > 0)) ? <label>配音参考音频<Select mode="multiple" allowClear aria-label={`配音参考音频 ${node.id}`} value={references} options={audios.map(audio => ({ value: audio.id, label: audio.title || "未命名音频" }))} onChange={onReferences} /></label> : null}
        {advanced.length ? <details><summary>查看已配置的配音参数组合</summary>{advanced.map((item, index) => <p key={`${item.audioSpeed}:${item.audioPitch}:${item.audioVolume}:${item.referenceAudios}:${index}`}>语速 {item.audioSpeed} · 音高 {item.audioPitch} · 音量 {item.audioVolume} · {item.referenceAudios} 个参考音频 · {item.pointsPerThousand} 积分/千字符</p>)}</details> : null}
    </>;
}
