import { Button } from "antd";
import { useEffect, useState, type ReactNode } from "react";
import { getMyPointAvailability, type PointAvailability } from "@/services/api/team-ledger";
import { getTeamCanvasSession } from "@/services/team-canvas-session";

const shortageText = {
    team: "团队余额不足，请联系管理员发放积分。",
    member: "个人剩余额度不足，请联系管理员调整使用上限。",
    both: "团队余额和个人剩余额度都不足，请联系管理员。",
};

export function TeamAvailablePoints({ required, session = getTeamCanvasSession()?.auth.session, refresh = 0 }: { required: number; session?: string; refresh?: number }) {
    const [availability, setAvailability] = useState<PointAvailability>();
    const [failed, setFailed] = useState(false);
    const [retry, setRetry] = useState(0);
    useEffect(() => {
        const controller = new AbortController();
        setAvailability(undefined);
        setFailed(false);
        if (session) {
            void getMyPointAvailability(session, required, controller.signal)
                .then((result) => {
                    if (controller.signal.aborted) return;
                    if (!Number.isSafeInteger(result?.available) || result.available < 0 || result.required !== required) throw new Error();
                    setAvailability(result);
                })
                .catch(() => {
                    if (!controller.signal.aborted) setFailed(true);
                });
        }
        return () => controller.abort();
    }, [session, required, refresh, retry]);

    if (!session) return null;
    if (failed)
        return (
            <div role="status">
                暂时无法读取可用积分。
                <Button size="small" onClick={() => setRetry((value) => value + 1)}>
                    重新读取
                </Button>
            </div>
        );
    if (!availability || availability.required !== required) return <div role="status">正在核对可用积分…</div>;
    return (
        <div role="status">
            <p>
                我当前可用 {availability.available} 积分。团队余额 {availability.teamBalance} 积分，{availability.memberRemaining === null ? "个人未设上限" : `个人剩余额度 ${availability.memberRemaining} 积分`}。
            </p>
            {availability.shortage && <p>{shortageText[availability.shortage]}</p>}
        </div>
    );
}

export function withTeamAvailablePoints(content: ReactNode, required: number, session?: string) {
    return (
        <>
            {content}
            <TeamAvailablePoints required={required} session={session} />
        </>
    );
}
