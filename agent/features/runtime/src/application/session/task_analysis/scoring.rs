//! 评分端口按实际连接配置绑定。授权在每次采集和派发时独立重检。
use super::{task_scoring_enabled, ScoringConfig, TaskAnalysis};
use crate::application::constants::TASK_REQUEST_WINDOW;
use parking_lot::Mutex;
use share::config::domain::snapshot::ConfigSnapshot;
use std::sync::Arc;
use tokio::sync::watch;
use tokio::time::Instant;

type Port = Arc<dyn systemone::ScoringPort>;
type Factory = Arc<dyn Fn(&ScoringConfig) -> Option<Port> + Send + Sync>;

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

impl Cached {
    fn needs_refresh(&self, config: &ScoringConfig) -> bool {
        self.config != *config
            || (self.port.is_none()
                && self
                    .attempted
                    .is_none_or(|at| at.elapsed() >= TASK_REQUEST_WINDOW))
    }
}

struct State {
    cache: Cached,
    // Each sender lives exactly as long as one load. Waiting receivers wake
    // on removal, including when the factory panics or is cancelled.
    loading: Vec<(ScoringConfig, watch::Sender<()>)>,
}

// 即使阻塞任务 panic 或被取消，也要释放去重占位，避免该配置永远无法重试。
struct LoadingGuard {
    state: Arc<Mutex<State>>,
    key: Option<ScoringConfig>,
}

impl LoadingGuard {
    fn finish(
        &mut self,
        key: ScoringConfig,
        port: Option<Port>,
        receiver: &watch::Receiver<ConfigSnapshot>,
    ) {
        let snapshot = receiver.borrow();
        let mut state = self.state.lock();
        state.loading.retain(|(loading, _)| loading != &key);
        // 配置已切换或撤销授权时丢弃迟到的结果，绝不覆盖当前配置的缓存。
        if task_scoring_enabled(&snapshot) && connection(snapshot.scoring()) == key {
            state.cache = Cached {
                config: key,
                port,
                attempted: Some(Instant::now()),
            };
        }
        self.key = None;
    }
}

impl Drop for LoadingGuard {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.state
                .lock()
                .loading
                .retain(|(loading, _)| loading != &key);
        }
    }
}

pub(super) struct Binding {
    state: Arc<Mutex<State>>,
    factory: Option<Factory>,
}

impl Binding {
    pub(super) fn new(config: ScoringConfig, port: Option<Port>, attempted: bool) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                cache: Cached {
                    config: connection(&config),
                    port,
                    attempted: attempted.then(Instant::now),
                },
                loading: Vec::new(),
            })),
            factory: None,
        }
    }

    pub(super) fn pending(&self, config: &ScoringConfig) -> Option<watch::Receiver<()>> {
        let key = connection(config);
        self.state
            .lock()
            .loading
            .iter()
            .find(|(item, _)| item == &key)
            .map(|(_, sender)| sender.subscribe())
    }

    // 热路径只查询已授权且已就绪的端口，不触发连接、探活或进程启动。
    pub(super) fn port(&self, config: &ScoringConfig) -> Option<Port> {
        let state = self.state.lock();
        if state.cache.config != connection(config) {
            return None;
        }
        state.cache.port.clone()
    }
}

impl TaskAnalysis {
    pub fn with_scoring_factory(
        mut self,
        factory: impl Fn(&ScoringConfig) -> Option<Port> + Send + Sync + 'static,
    ) -> Self {
        self.scoring_binding.factory = Some(Arc::new(factory));
        self
    }

    // 首次需要新端口时在独立阻塞任务重装；热路径立即返回，按配置去重并发加载。
    // 连接与等待有界，结果回写时按当前配置复核，过期的迟到结果直接丢弃。
    pub(super) fn refresh_scoring(&self) {
        let Some(factory) = self.scoring_binding.factory.clone() else {
            return;
        };
        let key = {
            let snapshot = self.config.borrow();
            if !task_scoring_enabled(&snapshot) {
                return;
            }
            connection(snapshot.scoring())
        };
        {
            let mut state = self.scoring_binding.state.lock();
            if !state.cache.needs_refresh(&key)
                || state.loading.iter().any(|(item, _)| item == &key)
            {
                return;
            }
            state.loading.push((key.clone(), watch::channel(()).0));
        }
        let state = Arc::clone(&self.scoring_binding.state);
        let receiver = self.config.clone();
        let mut guard = LoadingGuard {
            state,
            key: Some(key.clone()),
        };
        let reload = move || {
            let port = factory(&key);
            guard.finish(key, port, &receiver);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(reload);
            }
            // 没有 Tokio 上下文时也要把重装移出热路径，不能同步阻塞调用方。
            Err(_) => {
                let _ = std::thread::Builder::new()
                    .name("task-scoring-reload".into())
                    .spawn(reload);
            }
        }
    }
}
