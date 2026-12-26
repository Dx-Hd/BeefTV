//! 项目页面提交操作和变量，模型接收填写后的提示词。结构与 Go 内置输出契约一致。
use super::*;

const CHAPTER: &str = "你是短剧资产导演。按章节事实提取角色、场景和道具。同一身份的别名合并，不编造正文未出现的资产；未明确的视觉信息写“正文未明确”。角色包含剧情定位、稳定外貌服装体态、性格、一致性提示、三视图提示及语言、声音年龄、音色。场景描述空间布局、环境和光照；道具描述材质、形状及剧情用途。无对应资产时返回空数组。";
const TURNAROUND: &str = "制作专业人物三视图设定表。画面严格分成三个等宽竖向区域，从左到右依次为正面全身、右侧面全身、背面全身。三个视角必须是同一角色、同一服装、同一发型、同一体型和同一比例，采用站立中性姿势，完整显示头顶到脚底。背景使用纯净中性浅色和均匀设定稿光线，只负责分离轮廓，不得改变项目画风的绘画或渲染媒介。禁止文字、边框、道具说明、表情变化和额外人物。";
const CHAPTER_SCHEMA: &str = r##"{"type":"object","additionalProperties":false,"required":["characters","scenes","props"],"properties":{"characters":{"$ref":"#/$defs/characterBreakdown/properties/characters"},"scenes":{"type":"array","items":{"$ref":"#/$defs/asset"}},"props":{"type":"array","items":{"$ref":"#/$defs/asset"}}},"$defs":{"asset":{"type":"object","additionalProperties":false,"required":["name","description","prompt"],"properties":{"name":{"type":"string"},"description":{"type":"string"},"prompt":{"type":"string"}}},"characterBreakdown":{"type":"object","additionalProperties":false,"required":["characters"],"properties":{"characters":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["name","aliases","role","appearance","clothing","physique","personality","props","consistencyPrompt","multiViewPrompt","voiceLanguage","voiceAge","voiceTimbre"],"properties":{"name":{"type":"string"},"aliases":{"type":"array","items":{"type":"string"}},"role":{"type":"string"},"appearance":{"type":"string"},"clothing":{"type":"string"},"physique":{"type":"string"},"personality":{"type":"string"},"props":{"type":"string"},"consistencyPrompt":{"type":"string"},"multiViewPrompt":{"type":"string"},"voiceLanguage":{"type":"string"},"voiceAge":{"type":"string"},"voiceTimbre":{"type":"string"}}}}}}}}"##;
const OUTLINE_SCHEMA: &str = r#"{"type":"object","additionalProperties":false,"required":["title","synopsis","chapters"],"properties":{"title":{"type":"string"},"synopsis":{"type":"string"},"chapters":{"type":"array","minItems":1,"items":{"type":"object","additionalProperties":false,"required":["title","content"],"properties":{"title":{"type":"string"},"content":{"type":"string"}}}}}}"#;

fn compile(op: &str, vars: &Value) -> Result<String> {
    let field = |key: &str| {
        vars[key]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| DbError::Invalid(format!("项目生成缺少{key}")))
    };
    let json = |schema: &str| {
        format!("只输出符合以下 JSON Schema 的单一对象，不要附加说明或 Markdown 代码块。\n{schema}")
    };
    let prompt = match op {
        "chapter_assets_extract" => format!(
            "{CHAPTER}\n\n【项目名称】{}\n【章节名称】{}\n【项目画风】{}\n【章节正文】\n{}\n\n{}",
            field("项目名称")?,
            field("章节名称")?,
            field("项目画风")?,
            field("章节正文")?,
            json(CHAPTER_SCHEMA)
        ),
        "short_drama_outline" => format!(
            "你是短剧编剧。根据用户的一句话故事，生成一部短剧的标题、一句话简介和 {} 个章节。叙事采用{}结构，每章约 {} 字，使用{}视角，整体基调{}，主要角色约 {}，章节篇幅{}。\n\n【用户故事】\n{}\n\n{}",
            field("章节数量")?,
            field("叙事结构")?,
            field("每章字数")?,
            field("叙事视角")?,
            field("整体基调")?,
            field("角色规模")?,
            field("章节篇幅")?,
            field("用户故事")?,
            json(OUTLINE_SCHEMA)
        ),
        "character_turnaround" => format!(
            "{TURNAROUND}\n\n【角色名称】{}\n【项目画风】{}\n【角色设定】{}",
            field("角色名称")?,
            field("项目画风")?,
            field("角色设定")?
        ),
        _ => return Err(DbError::Invalid("项目生成类型无效".into())),
    };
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
    if !storyboard
        && !matches!(
            op,
            "chapter_assets_extract" | "short_drama_outline" | "character_turnaround"
        )
    {
        return Ok(());
    }
    active(db, user, project).await?;
    if meta["domainProjectId"]
        .as_str()
        .is_some_and(|v| v != project)
    {
        return Err(DbError::Forbidden("项目生成请求与目标项目不一致".into()));
    }
    if storyboard || op == "chapter_assets_extract" {
        require_unit(db, project, meta["chapterId"].as_str().unwrap_or("")).await?;
    }
    if storyboard {
        return Ok(());
    }
    let image = op == "character_turnaround";
    if (image && meta["operation"] != "character_turnaround")
        || (!image && !matches!(task_type, "canvas_text" | "text" | "text_replay"))
    {
        return Err(DbError::Invalid("项目生成类型与模板不符".into()));
    }
    *prompt = compile(op, &meta["promptTemplateVariables"])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_templates_bind_literals_and_include_structured_contracts() {
        let txt=compile("chapter_assets_extract",&json!({"项目名称":"朝","章节名称":"序","项目画风":"写实","章节正文":"天亮，{{项目画风}}"})).unwrap();
        assert!(
            txt.contains("天亮，{{项目画风}}")
                && txt.contains("multiViewPrompt")
                && txt.contains("scenes")
        );
        assert!(compile("character_turnaround", &json!({"角色名称":"小青"})).is_err());
        let image = compile(
            "character_turnaround",
            &json!({"角色名称":"小青","角色设定":"青衣","项目画风":"水墨"}),
        )
        .unwrap();
        assert!(image.contains("水墨") && image.contains("青衣") && image.contains("背面全身"));
        let outline=compile("short_drama_outline",&json!({"用户故事":"南方来信","章节数量":"3","叙事结构":"顺叙","每章字数":"200","叙事视角":"第一人称","整体基调":"轻松","角色规模":"两人","章节篇幅":"短"})).unwrap();
        assert!(
            outline.contains("南方来信")
                && outline.contains("3 个章节")
                && outline.contains("chapters")
        );
    }
}
