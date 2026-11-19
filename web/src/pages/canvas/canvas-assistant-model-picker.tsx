import { Select } from "antd";
import { assistantModelOptions, resolveAssistantModel } from "@/lib/assistant-model";
import { modelDisplayName, resolveModelChannel, useConfigStore } from "@/stores/use-config-store";
import { getTeamCanvasSession, type TeamCanvasSession } from "@/services/team-canvas-session";
import { selectTeamAssistantModel, useTeamAssistantModels } from "@/services/team-assistant-model";

function TeamAssistantModelPicker({ busy, session }: { busy: boolean; session: TeamCanvasSession }) {
    const catalog = useTeamAssistantModels(session);
    return <Select className="canvas-assistant-model" aria-label="助手模型" size="small" variant="borderless"
        value={catalog.selected || undefined} placeholder={catalog.status === "loading" ? "正在读取模型" : "暂无可用模型"}
        options={catalog.models.map(model => ({ value: model.modelKey, label: model.displayName, title: `${model.displayName} · ${model.pointsPerCall} 积分/次` }))}
        disabled={busy || catalog.models.length === 0} placement="topLeft" popupMatchSelectWidth={false}
        onChange={value => selectTeamAssistantModel(session, value)} />;
}

export function CanvasAssistantModelPicker({ busy }: { busy: boolean }) {
    const team = getTeamCanvasSession();
    return team ? <TeamAssistantModelPicker busy={busy} session={team} /> : <PersonalAssistantModelPicker busy={busy} />;
}

function PersonalAssistantModelPicker({ busy }: { busy: boolean }) {
    const config = useConfigStore((state) => state.config);
    const selected = resolveAssistantModel(config);
    const options = assistantModelOptions(config).map((value) => ({
        value,
        label: modelDisplayName(config, value),
        title: `${modelDisplayName(config, value)} · ${resolveModelChannel(config, value).name}`,
    }));
    return (
        <Select
            className="canvas-assistant-model"
            aria-label="助手模型"
            size="small"
            variant="borderless"
            value={selected || undefined}
            placeholder={options.length ? "选择助手模型" : "暂无可用模型"}
            options={options}
            disabled={busy || options.length === 0}
            placement="topLeft"
            popupMatchSelectWidth={false}
            onChange={(value) => {
                if (!busy && assistantModelOptions(useConfigStore.getState().config).includes(value)) {
                    useConfigStore.getState().updateConfig("assistantModel", value);
                }
            }}
        />
    );
}
