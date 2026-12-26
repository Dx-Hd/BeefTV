//! 仅单元测试可用的显式模拟渠道。
use super::*;
use base64::Engine as _;
use beeftv_providers::plugin_runtime::MediaOutput;
const MOCK_PNG_1X1_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
// 最小 ftyp mp4 头部字节（仅用于本地 mock 视频资源落盘）
const MOCK_MP4_PLACEHOLDER: &[u8] = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom";

pub(super) async fn run_mock_media_task(
    db: &Database,
    task: &TaskRow,
    kind: &str,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<TaskOutcome, TaskRunError> {
    let mock_req_id = format!("mock-{kind}-{}", &task.id[..task.id.len().min(8)]);
    let _ = repo::set_task_provider_request_id(db.pool(), &task.id, &mock_req_id).await;

    for (stage, progress) in [("submitting", 20), ("polling", 60), ("finalizing", 90)] {
        if *cancel_rx.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        let _ = repo::update_task_progress(db.pool(), &task.id, stage, progress, None).await;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(15)) => {}
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(TaskRunError::Cancelled);
                }
            }
        }
    }

    let raw_outputs = if kind == "video" {
        let b64 = base64::engine::general_purpose::STANDARD.encode(MOCK_MP4_PLACEHOLDER);
        vec![MediaOutput {
            kind: "video".to_string(),
            url: String::new(),
            b64_json: b64,
            mime_type: "video/mp4".to_string(),
            width: 1920,
            height: 1080,
            duration_ms: 5000,
        }]
    } else {
        vec![MediaOutput {
            kind: "image".to_string(),
            url: String::new(),
            b64_json: MOCK_PNG_1X1_B64.to_string(),
            mime_type: "image/png".to_string(),
            width: 1,
            height: 1,
            duration_ms: 0,
        }]
    };

    Ok(TaskOutcome::Media(MediaGenerationResult {
        direct: false,
        provider_request_id: mock_req_id,
        outputs: raw_outputs,
    }))
}

pub(super) async fn run_mock_text_task(
    db: &Database,
    text_replay: &TextReplayHub,
    task: &TaskRow,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<String, TaskRunError> {
    let prompt_preview: String = task.prompt.trim().chars().take(120).collect();
    let chunks = [
        "【本地模拟流式输出】",
        if prompt_preview.is_empty() {
            "已接收空白提示词任务。"
        } else {
            prompt_preview.as_str()
        },
        "\n分镜草案已生成完毕。",
    ];

    let mut acc = String::new();
    for (idx, chunk) in chunks.iter().enumerate() {
        if *cancel_rx.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        acc.push_str(chunk);
        let payload = json!({ "text": chunk }).to_string();
        let seq = text_replay.append(&task.id, "delta", payload.clone()).await;
        let _ =
            repo::append_task_text_delta(db.pool(), &task.user_id, &task.id, seq as i64, &payload)
                .await;
        let progress = (((idx + 1) * 90) / chunks.len()) as i64;
        let _ = repo::update_task_progress(db.pool(), &task.id, "streaming", progress, Some(&acc))
            .await;

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(15)) => {}
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(TaskRunError::Cancelled);
                }
            }
        }
    }

    Ok(acc)
}
