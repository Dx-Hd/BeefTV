import { Button } from "antd";
import { useRef, useState, type MouseEvent, type PointerEvent } from "react";
import { InfiniteCanvas } from "@/components/canvas/infinite-canvas";
import { parseCanvasWheelBehavior } from "@/lib/canvas/canvas-wheel";
import { scopedLocalStorage } from "@/lib/user-scope";
import { CanvasNodeType, type CanvasConnection, type CanvasNodeData, type Position, type ViewportTransform } from "@/types/canvas";
import { mediaRevision } from "@/services/resource-thumbnail";
import { TeamAudioPreview, TeamImagePreview, TeamVideoPreview } from "./member-video";

type Props = {
    session: string; onExpired: () => void; nodes: CanvasNodeData[]; connections: CanvasConnection[]; editable: boolean;
    selectedIds: string[]; onSelection: (ids: string[]) => void; onMove: (positions: Record<string, Position>) => void;
    onConnect: (from: string, to: string) => void; onDisconnect: (id: string) => void; onInspect: (id: string) => void;
};

export function TeamCanvasBoard({ session, onExpired, nodes, connections, editable, selectedIds, onSelection, onMove, onConnect, onDisconnect, onInspect }: Props) {
    const containerRef = useRef<HTMLDivElement>(null);
    const wheelBehavior = parseCanvasWheelBehavior(scopedLocalStorage.getItem("canvas:wheel-behavior"));
    const [viewport, setViewport] = useState<ViewportTransform>({ x: 24, y: 24, k: 0.8 });
    const [preview, setPreview] = useState<Record<string, Position>>({});
    const [linkFrom, setLinkFrom] = useState<string>();
    const [linkPoint, setLinkPoint] = useState<Position>();
    const [selectedConnection, setSelectedConnection] = useState<string>();
    const [box, setBox] = useState<{ x: number; y: number; width: number; height: number }>();
    const drag = useRef<{ pointerId: number; startX: number; startY: number; positions: Record<string, Position>; scale: number; moved: boolean } | null>(null);
    const marquee = useRef<{ pointerId: number; start: Position; end: Position; existing: string[] } | null>(null);
    const linkDrag = useRef<{ from: string; x: number; y: number; moved: boolean } | null>(null);
    const suppressClick = useRef(false);
    const suppressPortClick = useRef(false);
    const positions = new Map(nodes.map(node => [node.id, preview[node.id] || { x: Number.isFinite(node.position?.x) ? node.position.x : 0, y: Number.isFinite(node.position?.y) ? node.position.y : 0 }]));
    const previewable = (node: CanvasNodeData) => (node.type === CanvasNodeType.Image || node.type === CanvasNodeType.Video || node.type === CanvasNodeType.Audio) && node.metadata?.storageKey?.startsWith("resource:");
    const height = (id: string) => { const node = nodes.find(item => item.id === id); return node && previewable(node) ? node.type === CanvasNodeType.Audio ? 180 : 248 : 104; };
    const point = (event: { clientX: number; clientY: number }): Position => {
        const rect = containerRef.current!.getBoundingClientRect();
        return { x: (event.clientX - rect.left - viewport.x) / viewport.k, y: (event.clientY - rect.top - viewport.y) / viewport.k };
    };
    const start = (event: PointerEvent<HTMLButtonElement>, node: CanvasNodeData) => {
        event.stopPropagation(); suppressClick.current = false; setSelectedConnection(undefined);
        if (!editable || event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey) return;
        const selected = selectedIds.includes(node.id) ? selectedIds : [node.id];
        onSelection(selected);
        event.currentTarget.setPointerCapture(event.pointerId);
        drag.current = { pointerId: event.pointerId, startX: event.clientX, startY: event.clientY, positions: Object.fromEntries(selected.map(id => [id, positions.get(id)!])), scale: viewport.k, moved: false };
    };
    const movement = (event: { clientX: number; clientY: number }, current: NonNullable<typeof drag.current>) => Object.fromEntries(Object.entries(current.positions).map(([id, position]) => [id, { x: Math.round(position.x + (event.clientX - current.startX) / current.scale), y: Math.round(position.y + (event.clientY - current.startY) / current.scale) }]));
    const move = (event: PointerEvent<HTMLButtonElement>) => {
        const current = drag.current;
        if (!current || current.pointerId !== event.pointerId) return;
        if (Math.abs(event.clientX - current.startX) > 3 || Math.abs(event.clientY - current.startY) > 3) current.moved = true;
        if (current.moved) setPreview(movement(event, current));
    };
    const end = (event: PointerEvent<HTMLButtonElement>) => {
        const current = drag.current;
        if (!current || current.pointerId !== event.pointerId) return;
        drag.current = null; setPreview({});
        if (event.type === "pointerup" && current.moved) { suppressClick.current = true; onMove(movement(event, current)); }
    };
    const choose = (event: PointerEvent | MouseEvent, node: CanvasNodeData) => {
        if (suppressClick.current) { suppressClick.current = false; return; }
        if (event.ctrlKey || event.metaKey || event.shiftKey) onSelection(selectedIds.includes(node.id) ? selectedIds.filter(id => id !== node.id) : [...selectedIds, node.id]);
        else { onSelection([node.id]); onInspect(node.id); }
    };
    const boxMove = (event: PointerEvent<HTMLDivElement>) => {
        const current = marquee.current;
        if (!current || current.pointerId !== event.pointerId) return;
        current.end = point(event);
        setBox({ x: Math.min(current.start.x, current.end.x), y: Math.min(current.start.y, current.end.y), width: Math.abs(current.end.x - current.start.x), height: Math.abs(current.end.y - current.start.y) });
    };
    const boxEnd = (event: PointerEvent<HTMLDivElement>) => {
        const current = marquee.current;
        if (!current || current.pointerId !== event.pointerId) return;
        marquee.current = null; setBox(undefined);
        if (event.type !== "pointerup") return;
        const endPoint = point(event), left = Math.min(current.start.x, endPoint.x), right = Math.max(current.start.x, endPoint.x), top = Math.min(current.start.y, endPoint.y), bottom = Math.max(current.start.y, endPoint.y);
        onSelection([...new Set([...current.existing, ...nodes.filter(node => { const position = positions.get(node.id)!; return position.x <= right && position.x + 240 >= left && position.y <= bottom && position.y + height(node.id) >= top; }).map(node => node.id)])]);
    };
    const finishLink = (event: PointerEvent<HTMLButtonElement>) => {
        const current = linkDrag.current;
        if (!current) return;
        linkDrag.current = null; setLinkPoint(undefined);
        if (!current.moved || event.type !== "pointerup") return;
        suppressPortClick.current = true;
        const target = document.elementFromPoint(event.clientX, event.clientY)?.closest<HTMLElement>("[data-team-input]")?.dataset.teamInput;
        if (target) onConnect(current.from, target);
        setLinkFrom(undefined);
    };
    const edgePath = (from: Position, to: Position) => {
        const bend = Math.max(48, Math.abs(to.x - from.x) / 2);
        return `M ${from.x} ${from.y} C ${from.x + bend} ${from.y}, ${to.x - bend} ${to.y}, ${to.x} ${to.y}`;
    };

    return <div className="team-canvas-board" role="region" aria-label="团队画布概览" tabIndex={0} onPointerMove={boxMove} onPointerUp={boxEnd} onPointerCancel={boxEnd}>
        <InfiniteCanvas containerRef={containerRef} viewport={viewport} wheelBehavior={wheelBehavior} backgroundMode="dots" onViewportChange={setViewport} boxSelectEnabled={editable} onCanvasDeselect={() => { onSelection([]); setLinkFrom(undefined); setSelectedConnection(undefined); }} onCanvasMouseDown={event => {
            const startPoint = point(event);
            marquee.current = { pointerId: event.pointerId, start: startPoint, end: startPoint, existing: event.shiftKey || event.ctrlKey || event.metaKey ? selectedIds : [] };
            setSelectedConnection(undefined);
        }}>
            <svg className="team-canvas-connections" width="1" height="1">{connections.map(connection => {
                const from = positions.get(connection.fromNodeId), to = positions.get(connection.toNodeId);
                if (!from || !to) return null;
                return <path key={connection.id} role="button" tabIndex={0} aria-label={`连线 ${nodes.find(node => node.id === connection.fromNodeId)?.title || "节点"} 到 ${nodes.find(node => node.id === connection.toNodeId)?.title || "节点"}`} data-selected={selectedConnection === connection.id} d={edgePath({ x: from.x + 240, y: from.y + height(connection.fromNodeId) / 2 }, { x: to.x, y: to.y + height(connection.toNodeId) / 2 })} onPointerDown={event => event.stopPropagation()} onClick={() => setSelectedConnection(connection.id)} onKeyDown={event => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); setSelectedConnection(connection.id); } }} />;
            })}{linkFrom && linkPoint && positions.has(linkFrom) ? <path className="team-canvas-link-preview" d={edgePath({ x: positions.get(linkFrom)!.x + 240, y: positions.get(linkFrom)!.y + height(linkFrom) / 2 }, linkPoint)} /> : null}</svg>
            {nodes.map(node => {
                const position = positions.get(node.id)!;
                const summary = node.type === CanvasNodeType.Text ? node.metadata?.content : node.metadata?.composerContent || node.metadata?.prompt || "";
                const kind = node.type === CanvasNodeType.Text ? "文字" : node.type === CanvasNodeType.Image ? "图片" : node.type === CanvasNodeType.Video ? "视频" : node.type === CanvasNodeType.Audio ? "音频" : node.type === CanvasNodeType.Script ? "分镜" : node.type === CanvasNodeType.Workflow ? "工作流" : node.type;
                return <article key={node.id} data-node-id={node.id} data-selected={selectedIds.includes(node.id)} className="team-canvas-board-node" style={{ left: position.x, top: position.y, height: height(node.id) }}>
                    <button type="button" className="team-canvas-board-handle" aria-label={`画布节点 ${node.title || kind}`} aria-pressed={selectedIds.includes(node.id)} onPointerDown={event => start(event, node)} onPointerMove={move} onPointerUp={end} onPointerCancel={end} onClick={event => choose(event, node)}>
                        <span className="team-canvas-board-kind">{kind}</span><strong title={node.title}>{node.title || "未命名节点"}</strong><span className="team-canvas-board-summary" title={summary}>{summary || (node.metadata?.storageKey ? "已包含素材" : "点击查看节点")}</span>
                    </button>
                    {editable ? <><button type="button" className="team-canvas-port" data-side="input" data-team-input={node.id} aria-label={`连接到 ${node.title || kind}`} onPointerDown={event => event.stopPropagation()} onClick={() => { if (linkFrom) { onConnect(linkFrom, node.id); setLinkFrom(undefined); } }}>◦</button><button type="button" className="team-canvas-port" data-side="output" aria-label={`从 ${node.title || kind} 连出`} aria-pressed={linkFrom === node.id} onPointerDown={event => {
                        event.stopPropagation(); if (event.button !== 0) return;
                        event.currentTarget.setPointerCapture(event.pointerId); setLinkFrom(node.id);
                        linkDrag.current = { from: node.id, x: event.clientX, y: event.clientY, moved: false };
                    }} onPointerMove={event => { const current = linkDrag.current; if (current && (Math.abs(event.clientX - current.x) > 3 || Math.abs(event.clientY - current.y) > 3)) { current.moved = true; setLinkPoint(point(event)); } }} onPointerUp={finishLink} onPointerCancel={finishLink} onClick={() => { if (suppressPortClick.current) { suppressPortClick.current = false; return; } setLinkFrom(node.id); }}>◦</button></> : null}
                    {previewable(node) ? <div className="team-canvas-board-media" data-canvas-no-zoom onPointerDown={event => event.stopPropagation()}>{node.type === CanvasNodeType.Video ? <TeamVideoPreview version={mediaRevision(node.metadata?.content)} session={session} storageKey={node.metadata?.storageKey} onExpired={onExpired} /> : node.type === CanvasNodeType.Audio ? <TeamAudioPreview session={session} storageKey={node.metadata?.storageKey} onExpired={onExpired} /> : <TeamImagePreview thumbnail version={mediaRevision(node.metadata?.content)} session={session} storageKey={node.metadata?.storageKey} onExpired={onExpired} />}</div> : null}
                </article>;
            })}
            {box ? <div className="team-canvas-selection" style={{ left: box.x, top: box.y, width: box.width, height: box.height }} /> : null}
        </InfiniteCanvas>
        {linkFrom ? <p className="team-canvas-board-hint" role="status">点击另一个节点的输入连接点，或拖动连线。</p> : null}
        {!nodes.length ? <p className="team-canvas-board-empty">添加节点后可在这里排列</p> : null}
        <div className="team-canvas-board-controls" data-canvas-no-zoom>{editable && selectedConnection && connections.some(edge => edge.id === selectedConnection) ? <Button size="small" onClick={() => { onDisconnect(selectedConnection); setSelectedConnection(undefined); }}>删除选中连线</Button> : null}<Button size="small" aria-label="缩小团队画布" onClick={() => setViewport(current => ({ ...current, k: Math.max(0.2, current.k / 1.2) }))}>−</Button><span>{Math.round(viewport.k * 100)}%</span><Button size="small" aria-label="放大团队画布" onClick={() => setViewport(current => ({ ...current, k: Math.min(2, current.k * 1.2) }))}>+</Button></div>
    </div>;
}
