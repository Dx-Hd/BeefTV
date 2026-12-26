use super::*;
use futures::{StreamExt, stream};
use std::collections::BTreeSet;
mod remote;
mod source;
pub(super) use remote::SourceRegistry;

fn source_invalid() -> AppError {
    err(400, "plugin_source_invalid", "不支持的插件来源")
}
fn unavailable() -> AppError {
    err(502, "plugin_download_failed", "插件源不可用或响应无效")
}

pub(super) fn npm_spec(spec: &str) -> Option<(&str, &str)> {
    let (name, tag) = spec
        .rsplit_once('@')
        .filter(|(n, _)| !n.is_empty())
        .unwrap_or((spec, ""));
    if name.len() > 214
        || tag.len() > 96
        || !tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return None;
    }
    let valid = if let Some(scoped) = name.strip_prefix('@') {
        let (scope, package) = scoped.split_once('/')?;
        valid_id(scope) && valid_id(package)
    } else {
        valid_id(name)
    };
    valid.then_some((name, tag))
}
fn version_core(input: &str) -> Option<[u64; 3]> {
    let value = input
        .trim()
        .trim_start_matches('v')
        .split(['+', '-'])
        .next()?;
    let mut fields = value.split('.');
    let nums = [
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
    ];
    fields.next().is_none().then_some(nums)
}
pub(super) fn newer(latest: &str, current: &str) -> bool {
    matches!((version_core(latest),version_core(current)),(Some(a),Some(b)) if a>b)
}
fn lookup<'a>(registry: &'a Value, name: &str) -> Option<&'a Value> {
    items(&registry["plugins"])
        .iter()
        .find(|p| ["packageName", "npm", "id"].iter().any(|k| p[*k] == name))
}
fn package_name(p: &Value) -> &str {
    ["packageName", "npm", "id"]
        .iter()
        .map(|k| strval(&p[*k]))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}
fn npm_id(name: &str) -> String {
    name.trim_start_matches('@').replacen('/', "-", 1)
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Params {
    id: String,
    registry: String,
    q: String,
    cached: String,
}

async fn market(s: &AppState, a: Identity, q: &Params) -> Result<(SourceRegistry, Data)> {
    if q.q.len() > 256 || q.id.len() > 256 {
        return Err(source_invalid());
    }
    let data = Data::read(s, a).await?;
    Ok((SourceRegistry::new(&q.registry)?, data))
}

fn project(mut entry: Value, data: &Data) -> Value {
    let id = strval(&entry["id"]);
    let installed = data.index.records.get(id);
    entry["installed"] = json!(installed.is_some());
    entry["enabled"] = json!(
        installed.is_some_and(|r| data.user().state(&r.id, Some(r))["effectiveEnabled"] == true)
    );
    entry["bundled"] = json!(installed.is_some_and(Record::trusted));
    entry
}

fn from_npm(p: &Value, data: &Data, recommended: bool) -> Option<Value> {
    let name = strval(&p["name"]);
    npm_spec(name)?;
    let keywords = items(&p["keywords"]);
    if !recommended
        && (name == "beeftv-plugin-catalog"
            || !(name.contains("beeftv-plugin")
                || keywords
                    .iter()
                    .any(|k| k == "beeftv-plugin" || k == "beeftv")))
    {
        return None;
    }
    let author = if p["author"].is_string() {
        strval(&p["author"])
    } else {
        [
            strval(&p["author"]["name"]),
            strval(&p["publisher"]["username"]),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default()
    };
    Some(project(
        json!({
            "id":npm_id(name),"name":name,"packageName":name,"version":strval(&p["version"]),
            "description":strval(&p["description"]),"keywords":keywords,"tags":keywords,"author":author,
            "repository":strval(&p["links"]["repository"]),"homepage":strval(&p["links"]["homepage"]),
            "recommended":recommended,
        }),
        data,
    ))
}

fn matches_query(entry: &Value, q: &str) -> bool {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    [
        "name",
        "id",
        "packageName",
        "description",
        "category",
        "author",
    ]
    .iter()
    .any(|k| strval(&entry[*k]).to_lowercase().contains(&q))
        || items(&entry["tags"])
            .iter()
            .any(|v| strval(v).to_lowercase().contains(&q))
}

async fn curated_items(
    remote: &SourceRegistry,
    s: &AppState,
    data: &Data,
    q: &Params,
) -> Result<Vec<Value>> {
    let cached = matches!(q.cached.as_str(), "1" | "true");
    let registry = remote.curated(s, cached).await?;
    let mut output = vec![];
    for p in items(&registry["plugins"]) {
        let name = package_name(p);
        if npm_spec(name).is_none() || !matches_query(p, &q.q) {
            continue;
        }
        let mut item = p.clone();
        if strval(&item["id"]).is_empty() {
            item["id"] = json!(npm_id(name));
        }
        item["packageName"] = json!(name);
        item["repository"] = p["repo"].clone();
        item["readmeUrl"] = p["readme"].clone();
        item["tarballUrl"] = p["tarball"].clone();
        output.push(project(item, data));
    }
    if !cached {
        let names = items(&registry["packages"])
            .iter()
            .map(strval)
            .filter(|name| npm_spec(name).is_some())
            .take(32)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let extra: Vec<_> = stream::iter(names)
            .map(|name| async move { remote.npm(&name, "latest").await.ok() })
            .buffered(6)
            .collect()
            .await;
        for meta in extra.into_iter().flatten() {
            if let Some(entry) = from_npm(&meta, data, true).filter(|e| matches_query(e, &q.q)) {
                output.push(entry);
            }
        }
    }
    Ok(output)
}

pub(super) async fn curated(
    State(s): State<AppState>,
    a: Identity,
    Query(q): Query<Params>,
) -> ApiResult<Value> {
    let (remote, data) = market(&s, a, &q).await?;
    Ok(ok(
        json!({"items":curated_items(&remote,&s,&data,&q).await?}),
    ))
}

async fn search_npm(remote: &SourceRegistry, data: &Data, q: &str) -> Result<Vec<Value>> {
    for base in remote.registries() {
        let keyword = if base == remote::MIRROR {
            "beeftv-plugin"
        } else {
            "keywords:beeftv-plugin"
        };
        let mut url =
            url::Url::parse(&format!("{base}/-/v1/search")).map_err(|_| source_invalid())?;
        url.query_pairs_mut()
            .append_pair("text", format!("{q} {keyword}").trim())
            .append_pair("size", "30");
        if let Ok(raw) = remote.json(url.as_str()).await
            && raw["objects"].is_array()
        {
            let items = items(&raw["objects"])
                .iter()
                .filter_map(|value| from_npm(&value["package"], data, false))
                .filter(|entry| matches_query(entry, q))
                .collect();
            return Ok(items);
        }
    }
    Err(unavailable())
}

pub(super) async fn search(
    State(s): State<AppState>,
    a: Identity,
    Query(q): Query<Params>,
) -> ApiResult<Value> {
    let (remote, data) = market(&s, a, &q).await?;
    let (curated, public) = tokio::join!(
        curated_items(&remote, &s, &data, &q),
        search_npm(&remote, &data, &q.q)
    );
    let mut merged = vec![];
    let mut ids = BTreeSet::new();
    let failure = curated.is_err() && public.is_err();
    for entry in curated
        .unwrap_or_default()
        .into_iter()
        .chain(public.unwrap_or_default())
    {
        if ids.insert(strval(&entry["id"]).to_owned()) {
            merged.push(entry);
        }
    }
    for r in data
        .index
        .records
        .values()
        .filter(|r| r.visible(&data.actor) && !r.package_dir.is_empty())
    {
        let entry = project(
            json!({"id":r.id,"packageName":npm_spec(&r.package_spec).map(|(s,_)|s).unwrap_or(&r.id),
            "version":r.version(),"name":r.name(),"description":strval(&r.manifest["description"])}),
            &data,
        );
        if matches_query(&entry, &q.q) && ids.insert(r.id.clone()) {
            merged.push(entry);
        }
    }
    if failure && merged.is_empty() {
        return Err(unavailable().into());
    }
    Ok(ok(json!({"items":merged})))
}

pub(super) async fn readme(
    State(s): State<AppState>,
    a: Identity,
    Query(q): Query<Params>,
) -> ApiResult<Value> {
    let (remote, data) = market(&s, a, &q).await?;
    let (name, _) = npm_spec(&q.id).ok_or_else(source_invalid)?;
    if let Some(r) = data
        .index
        .records
        .get(&npm_id(name))
        .filter(|r| r.visible(&data.actor))
        && !strval(&r.manifest["documentation"]).is_empty()
    {
        return Ok(ok(json!({"readme":r.manifest["documentation"]})));
    }
    if let Ok(registry) = remote.curated(&s, false).await
        && let Some(p) = lookup(&registry, name)
        && !strval(&p["readme"]).is_empty()
    {
        let bytes = remote.bytes(strval(&p["readme"]), 1 << 20, 6).await?;
        let text = String::from_utf8(bytes).map_err(|_| unavailable())?;
        return Ok(ok(json!({"readme":text})));
    }
    for base in remote.registries() {
        if let Ok(meta) = remote
            .json(&format!("{base}/{}", name.replace('/', "%2f")))
            .await
            && let Some(text) = meta["readme"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 1 << 20)
        {
            return Ok(ok(json!({"readme":text})));
        }
    }
    Err(err(404, "plugin_readme_not_found", "没有可用的插件说明").into())
}

pub(super) async fn updates(
    State(s): State<AppState>,
    a: Identity,
    Query(q): Query<Params>,
) -> ApiResult<Value> {
    let (remote, data) = market(&s, a, &q).await?;
    let packages: Vec<_> = data
        .index
        .records
        .values()
        .filter(|r| r.visible(&data.actor) && r.source == "package")
        .filter_map(|r| {
            npm_spec(&r.package_spec).map(|(name, tag)| {
                (
                    r.id.clone(),
                    r.version().to_string(),
                    name.to_string(),
                    tag.to_string(),
                )
            })
        })
        .collect();
    if packages.is_empty() {
        return Ok(ok(json!({"updates":[],"upToDate":[]})));
    }
    let curated = remote.curated(&s, false).await.unwrap_or(Value::Null);
    let registry = &remote;
    let catalog = &curated;
    let results: Vec<_> = stream::iter(packages)
        .map(|(id, version, name, tag)| async move {
            let (latest, official) = if let Some(entry) =
                lookup(catalog, &name).filter(|e| !strval(&e["version"]).is_empty())
            {
                (
                    strval(&entry["version"]).to_owned(),
                    matches!(tag.as_str(), "" | "latest"),
                )
            } else {
                let meta = registry.npm(&name, "latest").await.ok()?;
                if meta["name"] != name {
                    return None;
                }
                (strval(&meta["version"]).to_owned(), false)
            };
            version_core(&latest)?;
            version_core(&version)?;
            Some((id, version, latest, official))
        })
        .buffered(6)
        .collect()
        .await;
    let mut updates = vec![];
    let mut current = vec![];
    for (id, version, latest, official) in results.into_iter().flatten() {
        if newer(&latest, &version) {
            updates.push(json!({"id":id,"version":version,"latest":latest,"official":official}));
        } else {
            current.push(id);
        }
    }
    Ok(ok(json!({"updates":updates,"upToDate":current})))
}
