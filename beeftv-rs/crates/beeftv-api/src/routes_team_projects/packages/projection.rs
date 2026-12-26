//! 先建立全部旧资源、素材、画板到新身份的映射，再解析跨画布引用。
use super::{
    AppError, Value,
    archive::Archive,
    db::{Canvas, Media, Plan},
    invalid, json,
};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

type Result<T> = std::result::Result<T, AppError>;
fn uid() -> String {
    Uuid::new_v4().to_string()
}
fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(invalid)
}
fn empty(v: &Value) -> bool {
    v.is_null()
        || v == ""
        || v.as_array().is_some_and(Vec::is_empty)
        || v.as_object().is_some_and(|m| m.is_empty())
}
fn allow(v: &Value, keys: &str) -> Result<()> {
    if v.as_object()
        .ok_or_else(invalid)?
        .iter()
        .any(|(k, x)| !empty(x) && !keys.split_ascii_whitespace().any(|a| a == k))
    {
        return Err(invalid());
    }
    Ok(())
}

#[derive(Default)]
struct Refs<'a> {
    media: HashMap<&'a str, &'a Media>,
    used: HashSet<String>,
    ids: HashMap<String, String>,
    source_by_key: HashMap<String, String>,
    bindings: HashMap<String, String>,
    strict: bool,
}

impl<'a> Refs<'a> {
    fn get(&mut self, key: &str) -> Result<&'a Media> {
        let value = self.media.get(key).copied().ok_or_else(invalid)?;
        self.used.insert(key.to_owned());
        Ok(value)
    }

    fn remap(&mut self, v: &mut Value, drawings: &HashSet<String>) -> Result<()> {
        match v {
            Value::Array(arr) => {
                for item in arr {
                    self.remap(item, drawings)?;
                }
            }
            Value::Object(obj) => {
                for (key, item) in obj {
                    if empty(item) {
                        continue;
                    }
                    let k = key.to_ascii_lowercase();
                    if k.contains("token")
                        || k.contains("secret")
                        || k.contains("password")
                        || matches!(
                            k.as_str(),
                            "apikey"
                                | "authorization"
                                | "cookie"
                                | "drawingids"
                                | "canvasids"
                                | "taskid"
                                | "operationid"
                                | "canvasid"
                                | "projectid"
                                | "workspaceprojectid"
                                | "folderid"
                                | "userid"
                                | "teamid"
                                | "memberid"
                        )
                        || ((k.ends_with("id") || k.ends_with("ids"))
                            && (k.contains("resource") || k.contains("asset") && key != "assetId"))
                    {
                        return Err(invalid());
                    }
                    match key.as_str() {
                        "storageKey" => {
                            *item = json!(format!("resource:{}", self.get(text(item)?)?.id))
                        }
                        "assetId" => *item = json!(self.ids.get(text(item)?).ok_or_else(invalid)?),
                        "drawingId" => {
                            if !drawings.contains(text(item)?) {
                                return Err(invalid());
                            }
                        }
                        _ => self.remap(item, drawings)?,
                    }
                }
            }
            Value::String(s) => {
                if s.starts_with("http:")
                    || s.starts_with("https:")
                    || s.starts_with("blob:")
                    || s.contains("asset://")
                {
                    return Err(invalid());
                }
                if s.starts_with("resource:") {
                    *s = format!("resource:{}", self.get(s)?.id);
                } else if let Some(path) = s
                    .strip_prefix("/api/team/resources/")
                    .or_else(|| s.strip_prefix("/api/resources/"))
                {
                    let old = path.strip_suffix("/file").ok_or_else(invalid)?;
                    *s = url(self.get(&format!("resource:{old}"))?);
                } else if s.contains("resource:") || s.starts_with("/api/") {
                    return Err(invalid());
                } else if s.contains("@[asset:") {
                    let mut value = String::new();
                    let mut rest = s.as_str();
                    while let Some((before, after)) = rest.split_once("@[asset:") {
                        let (old, tail) = after.split_once(']').ok_or_else(invalid)?;
                        let new = self.ids.get(old).ok_or_else(invalid)?;
                        value.push_str(before);
                        value.push_str(&format!("@[asset:{new}]"));
                        rest = tail;
                    }
                    value.push_str(rest);
                    *s = value;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn asset(&mut self, doc: &mut Value) -> Result<()> {
        let id = text(&doc["id"])?.to_owned();
        let kind = text(&doc["kind"])?.to_owned();
        let revision = text(&doc["teamRevision"])?;
        if revision.len() != 64
            || !revision
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || !empty(&doc["folderId"])
            || !empty(&doc["primaryVersionId"])
            || doc["pendingRemoteUpload"] == true
            || doc["portraitCertified"] == true
            || self.ids.insert(id.clone(), uid()).is_some()
        {
            return Err(invalid());
        }
        let data = &mut doc["data"];
        // 团队资源接口会为图片和音频一并返回值为零的无关维度。
        let unused: &[&str] = match kind.as_str() {
            "image" => &["durationMs"],
            "audio" => &["width", "height"],
            _ => &[],
        };
        let fields = data.as_object_mut().ok_or_else(invalid)?;
        for &field in unused {
            if fields.get(field).is_some_and(|v| v == 0) {
                fields.remove(field);
            }
        }
        allow(
            data,
            match kind.as_str() {
                "text" => "content description",
                "image" => "storageKey dataUrl width height mimeType bytes description",
                "audio" => "storageKey url durationMs mimeType bytes description",
                "video" => {
                    "storageKey url width height durationMs hasAudio mimeType bytes description"
                }
                _ => return Err(invalid()),
            },
        )?;
        if kind != "text" {
            let key = text(&data["storageKey"])?.to_owned();
            let file = self.get(&key)?;
            check_media(file, &kind, &key, data, true)?;
            self.bindings.insert(id.clone(), key.clone());
            self.source_by_key.entry(key).or_insert(id.clone());
        }
        doc["id"] = json!(self.ids[&id]);
        if doc["title"].as_str().is_none_or(str::is_empty) {
            doc["title"] = json!("导入素材");
        }
        let obj = doc.as_object_mut().ok_or_else(invalid)?;
        for key in ["teamRevision", "userId", "folderId"] {
            obj.remove(key);
        }
        Ok(())
    }

    fn node(&mut self, node: &mut Value, assets: &mut Vec<Value>) -> Result<()> {
        let kind = text(&node["type"])?.to_string();
        let title = node["title"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("导入素材")
            .to_owned();
        let data = &mut node["metadata"];
        let key = text(&data["storageKey"])?.to_string();
        let file = self.get(&key)?;
        check_media(file, &kind, &key, data, false)?;
        let id = if empty(&data["assetId"]) {
            String::new()
        } else {
            text(&data["assetId"])?.to_owned()
        };
        if let Some(binding) = self.bindings.get(&id) {
            if *binding != key {
                return Err(invalid());
            }
            return Ok(());
        }
        if !id.is_empty() && (self.strict || self.ids.contains_key(&id)) {
            return Err(invalid());
        }
        let source = if let Some(src) = self.source_by_key.get(&key) {
            src.clone()
        } else {
            let src = format!("generated:{}", uid());
            let target = uid();
            let mut media = json!({"storageKey":key,"mimeType":file.mime,"bytes":file.size});
            set_facts(file, &mut media, true);
            assets.push(
                json!({"id":target,"title":title,"kind":kind,"tags":[],"coverUrl":"","data":media}),
            );
            self.ids.insert(src.clone(), target);
            self.source_by_key.insert(key.clone(), src.clone());
            src
        };
        if id.is_empty() {
            data["assetId"] = json!(source);
        } else {
            self.ids.insert(id.clone(), self.ids[&source].clone());
            self.bindings.insert(id, key);
        }
        Ok(())
    }

    fn drawing(&mut self, d: &mut Value) -> Result<Value> {
        allow(
            d,
            "version drawingId engine revision snapshot updatedAt shapeCount pageCount previewPath generationRender",
        )?;
        Refs::default().remap(&mut d["snapshot"], &HashSet::new())?;
        let mut value = json!({"drawingId":format!("drawing-{}",uid()),"engine":"excalidraw","revision":0,
            "snapshot":d["snapshot"],"shapeCount":d["shapeCount"],"pageCount":1});
        if let Some(path) = d["previewPath"].as_str().filter(|s| !s.is_empty()) {
            value["previewResourceId"] = json!(self.get(&format!("drawing-preview:{path}"))?.id);
        }
        let render = &d["generationRender"];
        if !render.is_null() {
            allow(render, "path pageId width height mimeType background")?;
            let file = self.get(&format!("drawing-render:{}", text(&render["path"])?))?;
            if render["width"] != file.width
                || render["height"] != file.height
                || render["background"] != "white"
                || render["mimeType"] != "image/png"
            {
                return Err(invalid());
            }
            value["render"] = json!({"pageId":text(&render["pageId"])?,"width":file.width,"height":file.height,
                "resourceId":file.id,"storageKey":format!("resource:{}",file.id),"mimeType":"image/png","background":"white"});
        }
        Ok(value)
    }
}

fn url(file: &Media) -> String {
    format!("/api/team/resources/{}/file", file.id)
}
fn locator(value: &Value, key: &str) -> bool {
    if value.is_null()
        || value == ""
        || value == key
        || value.as_str().is_some_and(|v| v.starts_with("blob:"))
    {
        return true;
    }
    key.strip_prefix("resource:").is_some_and(|id| {
        value == &format!("/api/team/resources/{id}/file")
            || value == &format!("/api/resources/{id}/file")
    })
}
fn set_facts(m: &Media, v: &mut Value, asset: bool) {
    v["mimeType"] = json!(m.mime);
    v["bytes"] = json!(m.size);
    if m.kind != "audio" {
        v[if asset { "width" } else { "naturalWidth" }] = json!(m.width);
        v[if asset { "height" } else { "naturalHeight" }] = json!(m.height);
    }
    if m.kind != "image" {
        v["durationMs"] = json!(m.duration_ms);
    }
    if m.kind == "video" {
        v["hasAudio"] = json!(m.has_audio);
    }
}
fn check_media(m: &Media, kind: &str, key: &str, data: &mut Value, asset: bool) -> Result<()> {
    let field = match (asset, kind) {
        (false, _) => "content",
        (true, "image") => "dataUrl",
        _ => "url",
    };
    let matches = |k: &str, expected: i64| {
        !asset && data[k].is_null()
            || data[k].as_f64() == Some(expected as f64)
            || matches!(k, "width" | "height" | "naturalWidth" | "naturalHeight") && data[k] == 0
    };
    if m.kind != kind
        || ((asset || !empty(&data["mimeType"])) && data["mimeType"] != m.mime)
        || !matches("bytes", m.size)
        || !locator(&data[field], key)
        || !locator(&data["previewContent"], key)
        || kind == "image"
            && (!matches(if asset { "width" } else { "naturalWidth" }, m.width)
                || !matches(if asset { "height" } else { "naturalHeight" }, m.height))
    {
        return Err(invalid());
    }
    if kind == "audio" && !data["durationMs"].is_null() && data["durationMs"] != 0 {
        let actual = data["durationMs"].as_f64().ok_or_else(invalid)?;
        if actual <= 0.0
            || (actual - m.duration_ms as f64).abs()
                > if m.mime == "audio/mpeg" { 120.0 } else { 1.0 }
        {
            return Err(invalid());
        }
    }
    data[field] = json!("");
    data.as_object_mut()
        .ok_or_else(invalid)?
        .remove("previewContent");
    set_facts(m, data, asset);
    Ok(())
}

fn validate_structure(doc: &Value) -> Result<()> {
    allow(
        doc,
        "id revision remoteContentHash workspaceProjectId title canvasTitle createdAt updatedAt nodes connections starterMode appearance backgroundMode showImageInfo viewport",
    )?;
    if !empty(&doc["workspaceProjectId"]) && doc["workspaceProjectId"] != doc["id"] {
        return Err(invalid());
    }
    let nodes = doc["nodes"]
        .as_array()
        .filter(|a| a.len() <= 200)
        .ok_or_else(invalid)?;
    let mut all = HashMap::new();
    for node in nodes {
        allow(
            node,
            "id type title createdAt updatedAt position width height parentId metadata",
        )?;
        let id = text(&node["id"])?;
        let kind = text(&node["type"])?;
        let meta = &node["metadata"];
        let fields = match kind {
            "frame" => "frame status locked",
            "text" => "content prompt composerContent richText fontSize status locked",
            "image" => {
                "content previewContent assetId storageKey mimeType bytes naturalWidth naturalHeight assetTags assetCategory status locked manualSize nodeRole resultOrigin"
            }
            "audio" => {
                "content assetId storageKey mimeType bytes durationMs assetTags assetCategory status locked manualSize nodeRole resultOrigin"
            }
            "video" => {
                "content previewContent assetId storageKey mimeType bytes naturalWidth naturalHeight durationMs hasAudio assetTags assetCategory status locked manualSize nodeRole resultOrigin"
            }
            "drawing" => {
                "drawingId drawingEngine drawingRevision drawingUpdatedAt drawingShapeCount drawingPageCount drawingPreviewUrl drawingPreviewStorageKey content status locked"
            }
            _ => return Err(invalid()),
        };
        if !meta.is_null() {
            allow(meta, fields)?;
        }
        let frame = &meta["frame"];
        if kind == "frame" && !frame.is_null() {
            allow(frame, "collapsed expandedWidth expandedHeight")?;
            if !frame["collapsed"].is_boolean()
                || ["expandedWidth", "expandedHeight"]
                    .iter()
                    .any(|k| frame[*k].as_f64().is_none_or(|n| n <= 0.0))
            {
                return Err(invalid());
            }
        }
        if all.insert(id, node).is_some() {
            return Err(invalid());
        }
    }
    for &node in all.values() {
        let mut at = node;
        let mut visited = HashSet::new();
        while !empty(&at["parentId"]) {
            let parent = text(&at["parentId"])?;
            at = all.get(parent).ok_or_else(invalid)?;
            if at["type"] != "frame" || !visited.insert(parent) {
                return Err(invalid());
            }
        }
    }
    let mut ids = HashSet::new();
    for edge in doc["connections"].as_array().ok_or_else(invalid)? {
        if !ids.insert(text(&edge["id"])?)
            || !all.contains_key(text(&edge["fromNodeId"])?)
            || !all.contains_key(text(&edge["toNodeId"])?)
            || !empty(&edge["relation"])
            || !empty(&edge["storyboardRowId"])
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn bind(archive: Archive, plan: &mut Plan) -> Result<()> {
    let mut refs = Refs {
        strict: archive.has_assets,
        media: archive
            .media
            .iter()
            .zip(&plan.media)
            .map(|(f, m)| (f.key.as_str(), m))
            .collect(),
        ..Default::default()
    };
    let mut seen = HashSet::new();
    for mut asset in archive.assets {
        refs.asset(&mut asset)?;
        plan.assets.push(asset);
    }
    for source in archive.projects {
        let mut doc = source.project;
        validate_structure(&doc)?;
        if !seen.insert(text(&doc["id"])?.to_owned()) {
            return Err(invalid());
        }
        let obj = doc.as_object_mut().ok_or_else(invalid)?;
        for k in [
            "id",
            "projectId",
            "workspaceProjectId",
            "revision",
            "remoteContentHash",
            "folderId",
            "userId",
        ] {
            obj.remove(k);
        }
        let mut drawings = Vec::new();
        let mut versions = HashMap::new();
        for mut d in source.drawing_documents {
            let old = text(&d["drawingId"])?.to_owned();
            if versions
                .insert(
                    old.clone(),
                    (d["revision"].clone(), d["shapeCount"].clone()),
                )
                .is_some()
            {
                return Err(invalid());
            }
            drawings.push((old, refs.drawing(&mut d)?));
        }
        let mut used = HashSet::new();
        for node in doc["nodes"].as_array_mut().ok_or_else(invalid)? {
            match node["type"].as_str() {
                Some("image" | "audio" | "video") => refs.node(node, &mut plan.assets)?,
                Some("drawing") => {
                    let meta = &mut node["metadata"];
                    let old = text(&meta["drawingId"])?;
                    let (version, shapes) = versions.get(old).ok_or_else(invalid)?;
                    if meta["drawingRevision"] != *version
                        || meta["drawingShapeCount"] != *shapes
                        || meta["drawingPageCount"] != 1
                    {
                        return Err(invalid());
                    }
                    used.insert(old.to_owned());
                    let fields = meta.as_object_mut().ok_or_else(invalid)?;
                    fields.remove("drawingPreviewUrl");
                    fields.remove("drawingPreviewStorageKey");
                }
                _ => {}
            }
        }
        if used.len() != versions.len() {
            return Err(invalid());
        }
        plan.canvases.push(Canvas {
            id: uid(),
            document: doc,
            drawings,
        });
    }
    let urls: HashMap<_, _> = plan
        .media
        .iter()
        .map(|m| (format!("resource:{}", m.id), url(m)))
        .collect();
    for doc in &mut plan.assets {
        refs.remap(doc, &HashSet::new())?;
        if doc["kind"] != "text" {
            let key = if doc["kind"] == "image" {
                "dataUrl"
            } else {
                "url"
            };
            let path = urls
                .get(text(&doc["data"]["storageKey"])?)
                .ok_or_else(invalid)?;
            doc["data"][key] = json!(path);
        }
    }
    for canvas in &mut plan.canvases {
        let ids = canvas.drawings.iter().map(|(id, _)| id.clone()).collect();
        refs.remap(&mut canvas.document, &ids)?;
        for node in canvas.document["nodes"]
            .as_array_mut()
            .ok_or_else(invalid)?
        {
            if matches!(node["type"].as_str(), Some("image" | "video" | "audio")) {
                let path = urls
                    .get(text(&node["metadata"]["storageKey"])?)
                    .ok_or_else(invalid)?;
                node["metadata"]["content"] = json!(path);
            }
        }
    }
    if refs.used.len() != refs.media.len() {
        return Err(invalid());
    }
    Ok(())
}
