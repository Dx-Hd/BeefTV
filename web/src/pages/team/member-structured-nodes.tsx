import { Button, Checkbox, Input, InputNumber, Select } from "antd";
import { createStoryboardRow } from "@/lib/canvas/canvas-project-domain";
import type { WorkflowDefinition, WorkflowNode } from "@/services/api/canvas-workflows";
import { CanvasNodeType, type CanvasNodeData, type CanvasNodeMetadata, type StoryboardRow } from "@/types/canvas";

type Props = {
    node: CanvasNodeData; nodes: CanvasNodeData[]; disabled: boolean;
    models: Record<"image" | "video" | "audio", Array<{ value: string; label: string }>>;
    onMetadata: (metadata: CanvasNodeMetadata) => void;
    onMaterializeShot: (rowId: string, kind: "image" | "video") => void;
    onExpandWorkflow: () => void;
};

export function TeamStructuredNodeEditor({ node, nodes, disabled, models, onMetadata, onMaterializeShot, onExpandWorkflow }: Props) {
    if (node.type === CanvasNodeType.Script) {
        const storyboard = node.metadata?.storyboard || { rows: [], visibleColumns: [], referenceNodeIds: [] };
        const rows = storyboard.rows;
        const write = (next: StoryboardRow[]) => onMetadata({ ...node.metadata, storyboard: { ...storyboard, rows: next.map((row, index) => ({ ...row, shotNumber: index + 1 })) } });
        const patch = (id: string, value: Partial<StoryboardRow>) => write(rows.map(row => row.id === id ? { ...row, ...value } : row));
        return <section className="team-member-form" aria-label={`分镜编辑 ${node.id}`}>
            <div className="team-member-actions"><h2>分镜</h2><Button disabled={disabled} onClick={() => write([...rows, createStoryboardRow(rows.length + 1)])}>添加镜头</Button></div>
            {rows.map((row, index) => <div className="team-member-node" key={row.id}>
                <div className="team-member-actions"><strong>镜头 {row.shotNumber}</strong><Button disabled={disabled || index === 0} onClick={() => { const next = [...rows]; [next[index - 1], next[index]] = [next[index], next[index - 1]]; write(next); }}>上移镜头</Button><Button disabled={disabled || index === rows.length - 1} onClick={() => { const next = [...rows]; [next[index + 1], next[index]] = [next[index], next[index + 1]]; write(next); }}>下移镜头</Button><Button disabled={disabled} onClick={() => write(rows.filter(item => item.id !== row.id))}>删除镜头</Button></div>
                <label>时长（秒）<InputNumber aria-label={`镜头 ${row.id} 时长`} min={1} max={60} value={row.durationSeconds} disabled={disabled} onChange={value => { if (value !== null) patch(row.id, { durationSeconds: value }); }} /></label>
                <label>画面描述<Input.TextArea aria-label={`镜头 ${row.id} 画面描述`} value={row.plotDescription} disabled={disabled} onChange={event => patch(row.id, { plotDescription: event.target.value })} /></label>
                <label>台词与旁白<Input.TextArea aria-label={`镜头 ${row.id} 台词`} value={row.dialogue} disabled={disabled} onChange={event => patch(row.id, { dialogue: event.target.value })} /></label>
                <label>图片提示词<Input.TextArea aria-label={`镜头 ${row.id} 图片提示词`} value={row.imageGenerationPrompt} disabled={disabled} onChange={event => patch(row.id, { imageGenerationPrompt: event.target.value })} /></label>
                <label>视频提示词<Input.TextArea aria-label={`镜头 ${row.id} 视频提示词`} value={row.videoMotionPrompt} disabled={disabled} onChange={event => patch(row.id, { videoMotionPrompt: event.target.value })} /></label>
                <label>参考素材<Select mode="multiple" aria-label={`镜头 ${row.id} 参考素材`} disabled={disabled} value={row.assetBindings.map(binding => binding.nodeId)} options={nodes.filter(item => item.id !== node.id && item.metadata?.storageKey?.startsWith("resource:")).map(item => ({ value: item.id, label: item.title }))} onChange={ids => patch(row.id, { assetBindings: ids.map((nodeId: string, priority: number) => ({ nodeId, priority, role: nodes.find(item => item.id === nodeId)?.type === CanvasNodeType.Audio ? "audio" : nodes.find(item => item.id === nodeId)?.type === CanvasNodeType.Video ? "motion" : "style" })) })} /></label>
                <div className="team-member-actions"><Button disabled={disabled} onClick={() => onMaterializeShot(row.id, "image")}>{nodes.some(item => item.id === row.imageNodeId) ? "查看图片节点" : "创建镜头图片节点"}</Button><Button disabled={disabled} onClick={() => onMaterializeShot(row.id, "video")}>{nodes.some(item => item.id === row.videoNodeId) ? "查看视频节点" : "创建镜头视频节点"}</Button></div>
            </div>)}
        </section>;
    }
    const state = node.metadata?.reusableWorkflow;
    if (!state) return null;
    const definition = state.definition;
    const write = (next: WorkflowDefinition) => onMetadata({ ...node.metadata, reusableWorkflow: { ...state, definition: next } });
    const patch = (id: string, value: Partial<WorkflowNode>) => write({ ...definition, nodes: definition.nodes.map(step => step.id === id ? { ...step, ...value } : step) });
    const fields = (step: WorkflowNode, values: Record<string, string | number | boolean>) => patch(step.id, { config: { ...step.config, ...values } });
    return <section className="team-member-form" aria-label={`工作流编辑 ${node.id}`}>
        <div className="team-member-actions"><h2>工作流步骤</h2><Button disabled={disabled} onClick={() => write({ ...definition, nodes: [...definition.nodes, { id: crypto.randomUUID(), title: `步骤 ${definition.nodes.length + 1}`, role: "input", mediaType: "text", text: "" }] })}>添加工作流步骤</Button><Button disabled={disabled || !definition.nodes.length} onClick={onExpandWorkflow}>展开为画布节点</Button></div>
        {definition.nodes.map(step => <div className="team-member-node" key={step.id}>
            <label>步骤名称<Input aria-label={`步骤 ${step.id} 名称`} value={step.title} disabled={disabled} onChange={event => patch(step.id, { title: event.target.value })} /></label>
            <div className="team-member-actions"><label>角色<Select aria-label={`步骤 ${step.id} 角色`} value={step.role} disabled={disabled} options={[{ value: "input", label: "输入" }, { value: "constant", label: "固定素材" }, { value: "generation", label: "生成" }, { value: "operation", label: "处理步骤", disabled: true }, { value: "depth", label: "深度", disabled: true }]} onChange={role => patch(step.id, { role, ...(role === "generation" && step.mediaType === "text" ? { mediaType: "image" } : {}) })} /></label><label>类型<Select aria-label={`步骤 ${step.id} 类型`} value={step.mediaType} disabled={disabled} options={[{ value: "text", label: "文字" }, { value: "image", label: "图片" }, { value: "video", label: "视频" }, { value: "audio", label: "音频" }]} onChange={mediaType => patch(step.id, { mediaType })} /></label></div>
            {step.mediaType === "text" && step.role !== "generation" ? <label>文字<Input.TextArea aria-label={`步骤 ${step.id} 文字`} value={step.text || ""} disabled={disabled} onChange={event => patch(step.id, { text: event.target.value })} /></label> : null}
            {(step.role === "input" || step.role === "constant") && step.mediaType !== "text" ? <label>团队素材<Select aria-label={`步骤 ${step.id} 素材`} allowClear disabled={disabled} value={step.resourceId} options={nodes.filter(item => item.type === step.mediaType && item.metadata?.storageKey?.startsWith("resource:")).map(item => ({ value: item.metadata!.storageKey!.slice("resource:".length), label: item.title }))} onChange={resourceId => patch(step.id, { resourceId })} /></label> : null}
            {step.role === "generation" ? <><label>模型<Select aria-label={`步骤 ${step.id} 模型`} value={typeof step.config?.modelOption === "string" ? step.config.modelOption : undefined} disabled={disabled} options={step.mediaType === "text" ? [] : models[step.mediaType]} onChange={modelOption => fields(step, { modelOption })} /></label><label>提示词<Input.TextArea aria-label={`步骤 ${step.id} 提示词`} value={typeof step.config?.prompt === "string" ? step.config.prompt : ""} disabled={disabled} onChange={event => fields(step, { prompt: event.target.value })} /></label></> : null}
            {step.role === "operation" ? <label>操作标识<Input aria-label={`步骤 ${step.id} 操作`} value={step.operationId || ""} disabled={disabled} onChange={event => patch(step.id, { operationId: event.target.value })} /></label> : null}
            {Object.entries(step.config || {}).filter(([key]) => key !== "modelOption" && key !== "prompt").map(([key, value]) => <label key={key}>{key}{typeof value === "number" ? <InputNumber aria-label={`步骤 ${step.id} 参数 ${key}`} value={value} disabled={disabled} onChange={next => { if (next !== null) fields(step, { [key]: next }); }} /> : typeof value === "boolean" ? <Checkbox aria-label={`步骤 ${step.id} 参数 ${key}`} checked={value} disabled={disabled} onChange={event => fields(step, { [key]: event.target.checked })} /> : <Input aria-label={`步骤 ${step.id} 参数 ${key}`} value={value} disabled={disabled} onChange={event => fields(step, { [key]: event.target.value })} />}</label>)}
            <label>上游步骤<Select mode="multiple" aria-label={`步骤 ${step.id} 上游`} disabled={disabled} value={definition.edges.filter(edge => edge.toNodeId === step.id).map(edge => edge.fromNodeId)} options={definition.nodes.filter(item => item.id !== step.id).map(item => ({ value: item.id, label: item.title }))} onChange={ids => write({ ...definition, edges: [...definition.edges.filter(edge => edge.toNodeId !== step.id), ...ids.map((fromNodeId: string, order: number) => ({ fromNodeId, toNodeId: step.id, order }))] })} /></label>
            <div className="team-member-actions"><Checkbox disabled={disabled} checked={definition.outputNodeIds.includes(step.id)} onChange={event => write({ ...definition, outputNodeIds: event.target.checked ? [...new Set([...definition.outputNodeIds, step.id])] : definition.outputNodeIds.filter(id => id !== step.id) })}>作为输出</Checkbox><Button disabled={disabled} onClick={() => write({ ...definition, nodes: definition.nodes.filter(item => item.id !== step.id), edges: definition.edges.filter(edge => edge.fromNodeId !== step.id && edge.toNodeId !== step.id), outputNodeIds: definition.outputNodeIds.filter(id => id !== step.id) })}>删除工作流步骤</Button></div>
        </div>)}
    </section>;
}
