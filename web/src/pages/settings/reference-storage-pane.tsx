import { useEffect, useMemo, useState } from "react";
import { Alert, App, Button, Input, Switch } from "antd";
import { getDesktopAppBinding, type ReferenceStorageConfig } from "@/services/desktop-runtime";
import { getReferenceStorageSettings, saveReferenceStorageSettings, testReferenceStorageSettings, type ReferenceStorageInput } from "@/services/api/reference-storage";
import { isLocalRuntimeMode } from "@/lib/runtime-mode";

type ReferenceStorageTransport = {
    load: () => Promise<ReferenceStorageConfig>;
    save: (config: ReferenceStorageInput) => Promise<ReferenceStorageConfig>;
    test?: () => Promise<unknown>;
};

// Wails owns the settings in the packaged desktop app; the browser build talks
// to the same local Go workspace over HTTP. Hosted workspaces have neither.
function referenceStorageTransport(): ReferenceStorageTransport | null {
    const binding = getDesktopAppBinding();
    if (binding?.SaveReferenceStorage) {
        return {
            load: () => binding.ReferenceStorageSettings!(),
            save: (config) => binding.SaveReferenceStorage!(config),
            test: binding.TestReferenceStorage ? () => binding.TestReferenceStorage!() : undefined,
        };
    }
    if (!isLocalRuntimeMode()) return null;
    return { load: getReferenceStorageSettings, save: saveReferenceStorageSettings, test: testReferenceStorageSettings };
}

const fields = [
    ["endpoint", "S3 端点", "例如 https://cos.ap-guangzhou.myqcloud.com 或 R2 S3 地址"],
    ["bucket", "存储桶名称", "例如 beeftv-media（腾讯云含 -APPID）"],
    ["region", "区域", "R2 填 auto；COS 如 ap-guangzhou；OSS 如 cn-hangzhou"],
    ["accessKeyId", "Access Key ID", ""],
    ["publicBaseURL", "存储桶公网地址", "私有桶请留空，公开桶可填自己的分发地址"],
] as const;

export function ReferenceStoragePane() {
    const transport = useMemo(referenceStorageTransport, []);
    const { message } = App.useApp();
    const [config, setConfig] = useState<ReferenceStorageConfig>({ enabled: false, endpoint: "", bucket: "", region: "auto", accessKeyId: "", publicBaseURL: "", hasSecret: false });
    const [secret, setSecret] = useState("");
    const [busy, setBusy] = useState(false);
    const [loading, setLoading] = useState(true);
    const [loadError, setLoadError] = useState(false);
    const [testResult, setTestResult] = useState<{ success: boolean; detail: string } | null>(null);
    useEffect(() => {
        if (!transport) return;
        let active = true;
        void transport
            .load()
            .then((value) => {
                if (active) setConfig(value);
            })
            .catch(() => {
                if (active) setLoadError(true);
            })
            .finally(() => {
                if (active) setLoading(false);
            });
        return () => {
            active = false;
        };
    }, [transport]);
    if (!transport) return null;
    const save = async (test = false) => {
        setBusy(true);
        setTestResult(null);
        try {
            const value = await transport.save({ ...config, secretAccessKey: secret });
            setConfig(value);
            setLoadError(false);
            setSecret("");
            if (test) {
                await transport.test!();
                setTestResult({ success: true, detail: value.publicBaseURL ? "上传、公开读取和测试文件清理均已通过" : "上传和私有桶签名读取均已通过" });
            } else message.success("对象存储配置已保存");
        } catch (error) {
            const detail = error instanceof Error ? error.message : String(error);
            if (test) setTestResult({ success: false, detail });
            else message.error(detail);
        } finally {
            setBusy(false);
        }
    };
    return (
        <section className="settings-section storage-settings-block space-y-4" aria-label="参考素材对象存储">
            <div className="settings-pane-header">
                <div className="min-w-0">
                    <h2>参考素材对象存储</h2>
                </div>
            </div>
            <label className="flex items-center justify-between gap-4 text-sm">
                <span>生成时上传需要公网地址的参考素材</span>
                <Switch checked={config.enabled} disabled={busy || loading} onChange={(enabled) => { setTestResult(null); setConfig((value) => ({ ...value, enabled })); }} />
            </label>
            <p className="text-sm leading-6 text-foreground/60">启用后，需要在线素材的渠道会使用上传后的链接。原始素材仍保存在本机；存储及流量由你的存储服务计费。</p>
            <div className="grid min-w-0 gap-4 md:grid-cols-2">
                {fields.map(([key, label, placeholder]) => (
                    <label key={key} className="block min-w-0 space-y-2 text-sm">
                        <span>{label}</span>
                        <Input aria-label={label} value={config[key]} placeholder={placeholder} disabled={busy || loading} autoComplete="off" onChange={(event) => { setTestResult(null); setConfig((value) => ({ ...value, [key]: event.target.value })); }} />
                    </label>
                ))}
                <label className="block min-w-0 space-y-2 text-sm">
                    <span>Secret Access Key</span>
                    <Input.Password
                        aria-label="Secret Access Key"
                        value={secret}
                        autoComplete="new-password"
                        placeholder={config.hasSecret ? "已保存，留空保持" : "请输入访问密钥"}
                        disabled={busy || loading}
                        onChange={(event) => { setTestResult(null); setSecret(event.target.value); }}
                    />
                </label>
            </div>
            {loadError ? (
                <p role="alert" className="text-sm text-destructive">
                    已有对象存储配置无法读取（如本机密钥已重置），可直接保存关闭对象存储，或重新填写完整配置与 Secret Key 后保存覆盖。
                </p>
            ) : null}
            {testResult && <Alert showIcon type={testResult.success ? "success" : "error"} title={testResult.success ? "存储测试通过" : "存储测试未通过"} description={testResult.detail} />}
            <div className="flex flex-wrap gap-3">
                <Button onClick={() => void save()} loading={busy} disabled={loading}>保存对象存储配置</Button>
                {transport.test && <Button onClick={() => void save(true)} loading={busy} disabled={loading || !config.enabled} title={!config.enabled ? "请先开启上方「生成时上传需要公网地址的参考素材」开关" : undefined}>保存并测试上传</Button>}
            </div>
            <p className="text-sm leading-6 text-foreground/60">私有桶使用一小时有效的签名下载链接。连接测试会复用一张小图片，只需上传和读取权限。配置公开分发地址时，测试结束会删除测试图片。</p>
        </section>
    );
}
