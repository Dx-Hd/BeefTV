import { Alert, Button } from "antd";
import { useEffect, useState } from "react";
import { ApiError } from "@/services/api/request";

export function useTeamDashboardSection<T>(session: string, refresh: number, onExpired: () => void, load: (token: string, signal?: AbortSignal) => Promise<T>) {
    const [data, setData] = useState<T>();
    const [error, setError] = useState("");
    const [loading, setLoading] = useState(true);
    const [retry, setRetry] = useState(0);
    useEffect(() => {
        const request = new AbortController();
        setLoading(true);
        setError("");
        void load(session, request.signal)
            .then((value) => {
                if (!request.signal.aborted) setData(value);
            })
            .catch((cause: unknown) => {
                if (request.signal.aborted) return;
                if (cause instanceof ApiError && cause.status === 401) onExpired();
                else setError(cause instanceof Error ? cause.message : "读取失败");
            })
            .finally(() => {
                if (!request.signal.aborted) setLoading(false);
            });
        return () => request.abort();
    }, [session, refresh, retry, onExpired, load]);
    return { data, setData, loading, error, retry: () => setRetry((value) => value + 1) };
}

export function TeamSectionStatus({ title, section }: { title: string; section: { data?: unknown; loading: boolean; error: string; retry(): void } }) {
    if (section.error)
        return (
            <Alert
                type="error"
                showIcon
                title={title + "读取失败"}
                description={section.error}
                action={
                    <Button size="small" onClick={section.retry}>
                        重试
                    </Button>
                }
            />
        );
    if (section.loading && section.data === undefined) return <p role="status">正在读取{title}…</p>;
    return null;
}
