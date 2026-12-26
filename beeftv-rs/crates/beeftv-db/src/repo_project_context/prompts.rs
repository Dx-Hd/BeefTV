//! 项目页面提交操作和变量，模型接收填写后的提示词。结构与 Go 内置输出契约一致。
use super::*;

async fn compile(db: &mut SqliteConnection, user: &str, op: &str, vars: &Value) -> Result<String> {
    let required: &[&str] = match op {
        "character_extract" | "chapter_assets_extract" => {
            &["项目名称", "章节名称", "项目画风", "章节正文"]
        }
        "short_drama_outline" => &[
            "章节数量",
            "叙事结构",
            "每章字数",
            "叙事视角",
            "整体基调",
            "角色规模",
            "章节篇幅",
            "用户故事",
        ],
        "character_turnaround" => &["角色名称", "角色设定", "项目画风"],
        "skill_draft" => &["用户想法"],
        _ => &[],
    };
    for key in required {
        if vars[*key].as_str().is_none_or(|v| v.trim().is_empty()) {
            return Err(DbError::Invalid(format!("项目生成缺少{key}")));
        }
    }
    let prompt = crate::repo_prompts::compile(db, user, op, vars).await?;
    if prompt.trim().is_empty() {
        return Err(DbError::Invalid("提示词模板没有生成有效内容".into()));
    }
    Ok(prompt)
}

pub(crate) async fn prepare(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    task_type: &str,
    input: &Value,
    prompt: &mut String,
) -> Result<()> {
    let meta = &input["metadata"];
    let op = meta["promptTemplateOperation"].as_str().unwrap_or("");
    let storyboard = meta["source"] == "short-drama-chapter-storyboard";
    if storyboard
        || matches!(
            op,
            "chapter_assets_extract"
                | "character_extract"
                | "short_drama_outline"
                | "character_turnaround"
        )
    {
        active(db, user, project).await?;
        if meta["domainProjectId"]
            .as_str()
            .is_some_and(|v| v != project)
        {
            return Err(DbError::Forbidden("项目生成请求与目标项目不一致".into()));
        }
        if storyboard || matches!(op, "chapter_assets_extract" | "character_extract") {
            require_unit(db, project, meta["chapterId"].as_str().unwrap_or("")).await?;
        }
    }
    if op.is_empty() {
        return Ok(());
    }
    let allowed = match op {
        "character_turnaround" => {
            meta["operation"] == "character_turnaround"
                && matches!(task_type, "image" | "canvas_image")
        }
        "storyboard_first_frame" => {
            matches!(task_type, "image" | "canvas_image" | "canvas_text" | "text")
        }
        "storyboard_video" => {
            matches!(task_type, "video" | "canvas_video" | "canvas_text" | "text")
        }
        _ => matches!(task_type, "canvas_text" | "text" | "text_replay"),
    };
    if !allowed {
        return Err(DbError::Invalid("项目生成类型与模板不符".into()));
    }
    *prompt = compile(db, user, op, &meta["promptTemplateVariables"]).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn project_templates_bind_literals_and_include_structured_contracts() {
        let database = crate::Database::open_in_memory().await.unwrap();
        crate::repo_prompts::ensure_schema(database.pool())
            .await
            .unwrap();
        let mut db = database.pool().acquire().await.unwrap();
        let txt=compile(&mut db,"test","chapter_assets_extract",&json!({"项目名称":"朝","章节名称":"序","项目画风":"写实","章节正文":"天亮，{{项目画风}}"})).await.unwrap();
        assert!(
            txt.contains("天亮，{{项目画风}}")
                && txt.contains("multiViewPrompt")
                && txt.contains("scenes")
        );
        assert!(
            compile(
                &mut db,
                "test",
                "character_turnaround",
                &json!({"角色名称":"小青"})
            )
            .await
            .is_err()
        );
        let image = compile(
            &mut db,
            "test",
            "character_turnaround",
            &json!({"角色名称":"小青","角色设定":"青衣","项目画风":"水墨"}),
        )
        .await
        .unwrap();
        assert!(image.contains("水墨") && image.contains("青衣") && image.contains("背面全身"));
        let outline=compile(&mut db,"test","short_drama_outline",&json!({"用户故事":"南方来信","章节数量":"3","叙事结构":"顺叙","每章字数":"200","叙事视角":"第一人称","整体基调":"轻松","角色规模":"两人","章节篇幅":"短"})).await.unwrap();
        assert!(
            outline.contains("南方来信")
                && outline.contains("3 个章节")
                && outline.contains("chapters")
        );
    }
}
