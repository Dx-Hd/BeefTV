//! 在注册时保留真实的路径和 Axum 方法路由，供 OpenAPI 和已授权的工具发现共用。
//! 不能从 Go 规范反推路由，也不能让文档目录成为授权来源。
pub(crate) mod openapi;
use crate::AppState;
use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode, header::ALLOW},
    response::IntoResponse,
    routing::{MethodRouter, Route},
};
use futures::FutureExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    sync::{Arc, OnceLock},
};
use tower::{Layer, Service, ServiceExt};

pub(crate) struct ApiRoutes {
    inner: Router<AppState>,
    endpoints: Vec<(String, Option<MethodRouter<AppState>>)>,
}

pub(crate) struct Catalog {
    pub paths: BTreeMap<String, BTreeSet<String>>,
    pub yaml: OnceLock<axum::body::Bytes>,
}

impl ApiRoutes {
    pub fn new() -> Self {
        Self {
            inner: Router::new(),
            endpoints: vec![],
        }
    }

    pub fn route(mut self, path: &str, methods: MethodRouter<AppState>) -> Self {
        self.endpoints.push((path.into(), Some(methods.clone())));
        self.inner = self.inner.route(path, methods);
        self
    }

    // any 没有返回 405 的保留方法，单独登记，绝不把探测请求交给中转处理器。
    pub fn any(mut self, path: &str, methods: MethodRouter<AppState>) -> Self {
        self.endpoints.push((path.into(), None));
        self.inner = self.inner.route(path, methods);
        self
    }

    pub fn merge(mut self, other: Self) -> Self {
        self.endpoints.extend(other.endpoints);
        self.inner = self.inner.merge(other.inner);
        self
    }
    pub fn nest(mut self, prefix: &str, other: Self) -> Self {
        self.endpoints.extend(
            other
                .endpoints
                .into_iter()
                .map(|(path, methods)| (format!("{prefix}{path}"), methods)),
        );
        self.inner = self.inner.nest(prefix, other.inner);
        self
    }
    pub fn layer<L>(mut self, layer: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        self.inner = self.inner.layer(layer);
        self
    }
    pub fn map_router(mut self, f: impl FnOnce(Router<AppState>) -> Router<AppState>) -> Self {
        self.inner = f(self.inner);
        self
    }

    #[cfg(test)]
    pub fn with_state(self, state: AppState) -> Router {
        self.inner.with_state(state)
    }

    pub fn finish(self, state: &AppState) -> (Router<AppState>, Arc<Catalog>) {
        let mut paths = BTreeMap::<String, BTreeSet<String>>::new();
        for (path, endpoint) in self.endpoints {
            let list = paths.entry(path).or_default();
            let Some(methods) = endpoint else {
                list.extend(
                    [
                        "GET", "HEAD", "PUT", "PATCH", "POST", "DELETE", "OPTIONS", "TRACE",
                    ]
                    .map(str::to_owned),
                );
                continue;
            };
            // MethodRouter 的 Allow 由同一组注册方法产生，包含 get 隐含的 head。
            // 不支持的 HTTP 方法只走该路由的默认 405 回执，不执行任何业务请求。
            let req = Request::builder()
                .method(Method::from_bytes(b"DISCOVER").unwrap())
                .body(Body::empty())
                .unwrap();
            let response = methods
                .with_state::<()>(state.clone())
                .oneshot(req)
                .now_or_never()
                .expect("路由发现不得执行异步业务处理")
                .unwrap();
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            let allow = response.headers()[ALLOW].to_str().unwrap();
            list.extend(allow.split(',').map(|v| v.trim().to_owned()));
        }
        let catalog = Arc::new(Catalog {
            paths,
            yaml: OnceLock::new(),
        });
        (self.inner.layer(axum::Extension(catalog.clone())), catalog)
    }
}
