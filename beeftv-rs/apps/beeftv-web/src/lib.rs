//! BeefTV Rust 内置回退工作台与视口数学核心（`beeftv-web`）。
//!
//! - 优先由 `beeftv-server` / `beeftv-desktop` 托管既有 React 构建产物 `../web/dist`
//! - 当未构建静态前端时，回退至内置零外链工作台页面（`workbench.html`）

use beeftv_core::error::CODE_OK;
use serde::{Deserialize, Serialize};

const WORKBENCH_HTML: &str = include_str!("workbench.html");

/// 应用核心工作台路由定义与双向解析。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppRoute {
    Home,
    Projects,
    ProjectDetail { id: String },
    CanvasLibrary,
    CanvasEditor { id: String },
    Assets,
    Resources,
    Tasks,
    Workflows,
    WorkflowDetail { id: String },
    Skills,
    SkillHub,
    Plugins,
    Teams,
    ArtCritique,
    AssistantWorkspace,
    Diagnostics,
    SettingsProviders,
}

impl AppRoute {
    pub fn parse(path: &str) -> Self {
        let trimmed = path.trim().trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "/" {
            return Self::Home;
        }
        if let Some(id) = trimmed.strip_prefix("/projects/")
            && !id.is_empty()
        {
            return Self::ProjectDetail { id: id.to_string() };
        }
        if let Some(id) = trimmed.strip_prefix("/canvas/")
            && !id.is_empty()
        {
            return Self::CanvasEditor { id: id.to_string() };
        }
        if let Some(id) = trimmed.strip_prefix("/workflows/")
            && !id.is_empty()
        {
            return Self::WorkflowDetail { id: id.to_string() };
        }

        match trimmed {
            "/projects" => Self::Projects,
            "/canvas" => Self::CanvasLibrary,
            "/assets" => Self::Assets,
            "/resources" => Self::Resources,
            "/tasks" => Self::Tasks,
            "/workflows" => Self::Workflows,
            "/skills" => Self::Skills,
            "/skillhub" => Self::SkillHub,
            "/plugins" => Self::Plugins,
            "/teams" => Self::Teams,
            "/critiques" => Self::ArtCritique,
            "/assistant" => Self::AssistantWorkspace,
            "/diagnostics" => Self::Diagnostics,
            "/settings/providers" => Self::SettingsProviders,
            _ => Self::Home,
        }
    }

    pub fn to_path(&self) -> String {
        match self {
            Self::Home => "/".to_string(),
            Self::Projects => "/projects".to_string(),
            Self::ProjectDetail { id } => format!("/projects/{id}"),
            Self::CanvasLibrary => "/canvas".to_string(),
            Self::CanvasEditor { id } => format!("/canvas/{id}"),
            Self::Assets => "/assets".to_string(),
            Self::Resources => "/resources".to_string(),
            Self::Tasks => "/tasks".to_string(),
            Self::Workflows => "/workflows".to_string(),
            Self::WorkflowDetail { id } => format!("/workflows/{id}"),
            Self::Skills => "/skills".to_string(),
            Self::SkillHub => "/skillhub".to_string(),
            Self::Plugins => "/plugins".to_string(),
            Self::Teams => "/teams".to_string(),
            Self::ArtCritique => "/critiques".to_string(),
            Self::AssistantWorkspace => "/assistant".to_string(),
            Self::Diagnostics => "/diagnostics".to_string(),
            Self::SettingsProviders => "/settings/providers".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CanvasViewport {
    pub pan_x: f64,
    pub pan_y: f64,
    pub zoom: f64,
}

impl Default for CanvasViewport {
    fn default() -> Self {
        Self {
            pan_x: 0.0,
            pan_y: 0.0,
            zoom: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl CanvasViewport {
    pub fn world_to_screen(&self, wx: f64, wy: f64) -> (f64, f64) {
        (wx * self.zoom + self.pan_x, wy * self.zoom + self.pan_y)
    }

    pub fn screen_to_world(&self, sx: f64, sy: f64) -> (f64, f64) {
        ((sx - self.pan_x) / self.zoom, (sy - self.pan_y) / self.zoom)
    }

    pub fn zoom_at(&mut self, factor: f64, anchor_x: f64, anchor_y: f64) {
        let (wx, wy) = self.screen_to_world(anchor_x, anchor_y);
        self.zoom = (self.zoom * factor).clamp(0.1, 8.0);
        self.pan_x = anchor_x - wx * self.zoom;
        self.pan_y = anchor_y - wy * self.zoom;
    }

    pub fn rects_intersect(a: Rect, b: Rect) -> bool {
        a.x < b.x + b.width
            && a.x + a.width > b.x
            && a.y < b.y + b.height
            && a.y + a.height > b.y
    }
}

pub fn is_envelope_ok(code: i32) -> bool {
    code == CODE_OK
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn render_shell_html(workspace_id: &str) -> String {
    WORKBENCH_HTML.replace("__WORKSPACE_ID__", &escape_html(workspace_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_roundtrip_and_xss_escaping() {
        let route = AppRoute::parse("/canvas/ep-01");
        assert_eq!(route, AppRoute::CanvasEditor { id: "ep-01".into() });
        assert_eq!(route.to_path(), "/canvas/ep-01");
        assert_eq!(AppRoute::parse("/assistant"), AppRoute::AssistantWorkspace);
        assert!(is_envelope_ok(0));

        let html = render_shell_html("<script>alert(1)</script>");
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    }

    #[test]
    fn viewport_zoom_preserves_anchor_world_point() {
        let mut vp = CanvasViewport::default();
        let (wx_before, wy_before) = vp.screen_to_world(320.0, 180.0);
        vp.zoom_at(2.0, 320.0, 180.0);
        let (wx_after, wy_after) = vp.screen_to_world(320.0, 180.0);
        assert!((wx_before - wx_after).abs() < 1e-6);
        assert!((wy_before - wy_after).abs() < 1e-6);
        assert!(CanvasViewport::rects_intersect(
            Rect { x: 0.0, y: 0.0, width: 100.0, height: 100.0 },
            Rect { x: 50.0, y: 50.0, width: 80.0, height: 80.0 },
        ));
    }
}
