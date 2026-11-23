import { Button, InputNumber } from "antd";
import { useEffect, useState } from "react";
import type { TeamPointUsage } from "@/services/api/team";

export function MemberLimitEditor({ name, usage, busy, onSave }: { name: string; usage: TeamPointUsage; busy: boolean; onSave: (limit: number | null) => Promise<void> }) {
    const [value, setValue] = useState<number | null>(usage.limit);
    useEffect(() => setValue(usage.limit), [usage.limit, usage.limitRevision]);
    return <details><summary>管理{name}积分上限</summary><div className="space-y-2"><p>累计上限包含已结算和待结算积分，退还后释放额度；不设上限时仍受团队余额限制。</p><div className="flex flex-wrap items-center gap-2"><InputNumber aria-label={`${name}累计积分上限`} min={0} max={Number.MAX_SAFE_INTEGER} precision={0} value={value} disabled={busy} onChange={setValue} /><Button size="small" disabled={busy || value === null || !Number.isSafeInteger(value) || value < 0} onClick={() => void onSave(value)}>保存上限</Button><Button size="small" disabled={busy || usage.limit === null} onClick={() => void onSave(null)}>取消上限</Button></div></div></details>;
}
