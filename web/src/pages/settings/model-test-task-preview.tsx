import { Alert, Button } from "antd";
import { AppModal } from "@/components/ui/product/app-modal";
import { TaskResultMedia } from "@/components/generation/task-result-media";
import { useTaskDetails } from "@/hooks/use-task-details";

export function ModelTestTaskPreview({ taskId, onClose }: { taskId: string; onClose(): void }) {
    const detail = useTaskDetails(taskId, "model-connection-test");
    const task = detail.data?.task;
    let text = task?.textDraft;
    if (!text && task?.resultJson) {
        try {
            const result: unknown = JSON.parse(task.resultJson);
            if (result && typeof result === "object" && "text" in result && typeof result.text === "string") text = result.text;
        } catch { /* Older media results may contain a single URL. */ }
    }
    return <AppModal title="本次模型测试" open width={760} onCancel={onClose} footer={<Button onClick={onClose}>返回模型配置</Button>}>
        {detail.isError && <Alert type="error" title="任务读取失败" description={detail.error.message} action={<Button onClick={() => void detail.refetch()}>重试</Button>} />}
        {detail.isLoading && <p role="status">正在读取任务…</p>}
        {task && <>
            {task.error && <Alert type="error" title={task.error} />}
            {text && <p className="whitespace-pre-wrap">{text}</p>}
            <TaskResultMedia task={task} />
            {!task.error && !text && !task.resultJson && !task.outputs?.length && <p role="status">{task.stage || "等待任务结果"}</p>}
        </>}
    </AppModal>;
}
