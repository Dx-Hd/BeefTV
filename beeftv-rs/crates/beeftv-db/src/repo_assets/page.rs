use super::*;
use chrono::{Duration, Utc};
use std::collections::BTreeMap;

// web 的 project 是展示标签。project_id 是已验证的业务项目关系，不能由素材里的 metadata 决定权限。
#[derive(Default, Debug)]
pub struct Filter {
    pub page: i64,
    pub page_size: i64,
    pub kind: String,
    pub category: String,
    pub status: String,
    pub query: String,
    pub folder_id: Option<String>,
    pub favorite: bool,
    pub recent: bool,
    pub project: String,
    pub project_id: String,
    pub generated: bool,
}

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Facets {
    kind_counts: BTreeMap<String, i64>,
    category_counts: BTreeMap<String, i64>,
    folder_counts: BTreeMap<String, i64>,
    project_counts: BTreeMap<String, i64>,
    generated_kind_counts: BTreeMap<String, i64>,
    generated_total: i64,
    recent_total: i64,
    favorite_total: i64,
}

pub struct Page {
    pub items: Vec<AssetRow>,
    pub facets: Option<Facets>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    pub has_more: bool,
}

// 单次扫描只保留轻量索引，筛选后才为本页读取原始媒体正文。分类计数受状态影响，
// 收藏、近 30 天、项目标签和生成历史则始终以工作区全部未归档素材为基数。
const INDEX_SQL: &str = r#"
WITH base AS (
    SELECT id,kind,COALESCE(category,'other') category,COALESCE(folder_id,'') folder,
           COALESCE(status,'draft') status,CAST(updated_at AS TEXT) stamp,
           CASE WHEN json_valid(payload_json) THEN payload_json ELSE '{}' END doc,
           CASE WHEN ?4='' THEN 1 ELSE
              LOWER(title) LIKE '%'||?4||'%' OR LOWER(payload_json) LIKE '%'||?4||'%'
           END matches_text
    FROM assets WHERE user_id=?1 AND kind<>'entity'
       AND (?12='' OR EXISTS(SELECT 1 FROM project_asset_links WHERE project_id=?12 AND asset_id=assets.id))
), facts AS MATERIALIZED (
    SELECT id,kind,category,folder,stamp,julianday(stamp) modified,matches_text,
        status<>'archived' active,
        CASE ?2 WHEN '' THEN 1 WHEN 'active' THEN status<>'archived' ELSE status=?2 END matches_status,
        julianday(stamp)>=julianday(?3) recent,
        json_extract(doc,'$.metadata.favorite') IN (1,'true','1') favorite,
        COALESCE(NULLIF(TRIM(CAST(json_extract(doc,'$.metadata.projectName') AS TEXT)),''),
            CASE WHEN json_array_length(doc,'$.metadata.projectIds')>0 THEN '已关联项目' ELSE '未关联项目' END) project_label,
        kind IN ('image','video','audio') AND (json_extract(doc,'$.source')='生成任务'
            OR json_type(doc,'$.metadata.generationEffectKey')='text') generated
    FROM base
), filtered AS (
    SELECT id,modified,stamp FROM facts WHERE matches_status AND matches_text
       AND (?5='' OR kind=?5) AND (?6='' OR category=?6) AND (?7 IS NULL OR folder=?7)
       AND (NOT ?8 OR favorite) AND (NOT ?9 OR recent)
       AND (?10='' OR project_label=?10) AND (NOT ?11 OR generated)
)
SELECT 'page',json_group_array(id),(SELECT COUNT(*) FROM filtered)
    FROM (SELECT id FROM filtered ORDER BY modified DESC,stamp DESC,id DESC LIMIT ?13 OFFSET ?14)
UNION ALL SELECT 'kind',kind,COUNT(*) FROM facts WHERE matches_status AND ?12='' GROUP BY kind
UNION ALL SELECT 'category',category,COUNT(*) FROM facts WHERE matches_status AND ?12='' GROUP BY category
UNION ALL SELECT 'folder',folder,COUNT(*) FROM facts WHERE matches_status AND ?12='' GROUP BY folder
UNION ALL SELECT 'project',project_label,COUNT(*) FROM facts WHERE active AND ?12='' GROUP BY project_label
UNION ALL SELECT 'generated',kind,COUNT(*) FROM facts WHERE active AND generated AND ?12='' GROUP BY kind
UNION ALL SELECT 'favorite','',COUNT(*) FROM facts WHERE active AND favorite AND ?12=''
UNION ALL SELECT 'recent','',COUNT(*) FROM facts WHERE active AND recent AND ?12=''
"#;

pub async fn page(pool: &SqlitePool, user: &str, query: &Filter) -> Result<Page, DbError> {
    let page = query.page;
    let size = query.page_size.min(120);
    if page < 1 || size < 1 {
        return Err(DbError::Invalid("页码和每页数量必须是正整数".into()));
    }
    let offset = (page - 1)
        .checked_mul(size)
        .ok_or_else(|| DbError::Invalid("分页参数过大".into()))?;
    let mut tx = pool.begin().await?;
    let project = query.project_id.trim();
    if !project.is_empty() {
        crate::repo_project_context::owned(&mut tx, user, project).await?;
    }
    let index: Vec<(String, String, i64)> = sqlx::query_as(INDEX_SQL)
        .bind(user)
        .bind(query.status.trim())
        .bind((Utc::now() - Duration::days(30)).to_rfc3339())
        .bind(query.query.trim().to_lowercase())
        .bind(query.kind.trim())
        .bind(query.category.trim())
        .bind(query.folder_id.as_deref().map(str::trim))
        .bind(query.favorite)
        .bind(query.recent)
        .bind(query.project.trim())
        .bind(query.generated)
        .bind(project)
        .bind(size)
        .bind(offset)
        .fetch_all(&mut *tx)
        .await?;
    let mut facets = Facets::default();
    let mut total = 0;
    let mut ids = String::new();
    for (group, key, n) in index {
        match group.as_str() {
            "page" => {
                ids = key;
                total = n;
            }
            "kind" => {
                facets.kind_counts.insert(key, n);
            }
            "category" => {
                facets.category_counts.insert(key, n);
            }
            "folder" => {
                facets.folder_counts.insert(key, n);
            }
            "project" => {
                facets.project_counts.insert(key, n);
            }
            "generated" => {
                facets.generated_kind_counts.insert(key, n);
                facets.generated_total += n;
            }
            "favorite" => facets.favorite_total = n,
            "recent" => facets.recent_total = n,
            _ => unreachable!("unknown asset facet"),
        }
    }
    let items = selected(&mut tx, user, &ids).await?;
    tx.commit().await?;
    Ok(Page {
        items,
        facets: project.is_empty().then_some(facets),
        total,
        page,
        page_size: size,
        has_more: offset.saturating_add(size) < total,
    })
}
