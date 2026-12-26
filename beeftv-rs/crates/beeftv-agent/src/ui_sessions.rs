//! Short lived grants are private to one running workspace. A site login alone cannot replay a different login's grant.
use beeftv_core::{AppError, password::sha256_hex};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const UI_TTL_SECONDS: u64 = 30 * 60;

#[derive(Default)]
pub struct UiSessions {
    grants: Mutex<HashMap<String, Instant>>,
}

fn key(token: &str, login: &str) -> String {
    sha256_hex(&format!("{}:{}", token, sha256_hex(login)))
}

impl UiSessions {
    pub fn issue(&self, login: &str) -> Result<String, AppError> {
        let mut grants = self
            .grants
            .lock()
            .map_err(|_| AppError::new(503, "助手授权暂不可用"))?;
        let now = Instant::now();
        grants.retain(|_, until| *until > now);
        if grants.len() >= 512 {
            return Err(AppError::new(429, "临时授权过多，请稍后重试"));
        }
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        grants.insert(
            key(&token, login),
            now + Duration::from_secs(UI_TTL_SECONDS),
        );
        Ok(token)
    }

    pub fn accepts(&self, token: &str, login: &str) -> bool {
        if token.len() != 64 {
            return false;
        }
        self.grants
            .lock()
            .ok()
            .and_then(|g| g.get(&key(token, login)).copied())
            .is_some_and(|expires| expires > Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grants_do_not_outlive_their_login_workspace_or_ttl() {
        let sessions = UiSessions::default();
        let token = sessions.issue("first-login").unwrap();
        assert!(sessions.accepts(&token, "first-login"));
        assert!(!sessions.accepts(&token, "second-login"));
        assert!(!UiSessions::default().accepts(&token, "first-login"));
        *sessions.grants.lock().unwrap().values_mut().next().unwrap() = Instant::now();
        assert!(!sessions.accepts(&token, "first-login"));
    }
}
