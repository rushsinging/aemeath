//! 评分端口按实际连接配置绑定。授权在每次采集和派发时独立重检。
use super::{task_scoring_enabled, ScoringConfig, TaskAnalysis};
use crate::application::constants::TASK_REQUEST_WINDOW;
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::time::Instant;

type Port = Arc<dyn systemone::ScoringPort>;
type Factory = fn(&ScoringConfig) -> Option<Port>;

fn connection(config: &ScoringConfig) -> ScoringConfig {
    let mut key = config.clone();
    key.memory_recall = false;
    key.memory_rerank = false;
    key.skill_match = false;
    key.policy_triage = false;
    key
}

struct Cached {
    config: ScoringConfig,
    port: Option<Port>,
    attempted: Option<Instant>,
}

pub(super) struct Binding {
    cache: Mutex<Cached>,
    factory: Option<Factory>,
    refresh: Mutex<()>,
}

impl Binding {
    pub(super) fn new(config: ScoringConfig, port: Option<Port>, attempted: bool) -> Self {
        Self {
            cache: Mutex::new(Cached {
                config: connection(&config),
                port,
                attempted: attempted.then(Instant::now),
            }),
            factory: None,
            refresh: Mutex::new(()),
        }
    }

    pub(super) fn port(&self, config: &ScoringConfig) -> Option<Port> {
        let cache = self.cache.lock();
        if cache.config != connection(config) {
            return None;
        }
        cache.port.clone()
    }

    fn needs_refresh(&self, config: &ScoringConfig) -> bool {
        let cache = self.cache.lock();
        cache.config != *config
            || (cache.port.is_none()
                && cache
                    .attempted
                    .is_none_or(|at| at.elapsed() >= TASK_REQUEST_WINDOW))
    }
}

impl TaskAnalysis {
    pub fn with_scoring_factory(mut self, factory: Factory) -> Self {
        self.scoring_binding.factory = Some(factory);
        self
    }

    // 首次需要新端口时重装。探活不占用 watch 读锁或会话额度锁。
    pub(super) fn refresh_scoring(&self) {
        let binding = &self.scoring_binding;
        let Some(factory) = binding.factory else {
            return;
        };
        let current = || {
            let snapshot = self.config.borrow();
            task_scoring_enabled(&snapshot).then(|| connection(snapshot.scoring()))
        };
        let Some(config) = current() else { return };
        if !binding.needs_refresh(&config) {
            return;
        }
        let _refresh = binding.refresh.lock();
        if current().as_ref() != Some(&config) || !binding.needs_refresh(&config) {
            return;
        }
        let port = factory(&config);
        if current().as_ref() == Some(&config) {
            *binding.cache.lock() = Cached {
                config,
                port,
                attempted: Some(Instant::now()),
            };
        }
    }
}
