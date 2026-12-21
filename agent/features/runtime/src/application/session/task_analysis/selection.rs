use super::{AnalysisBackend, TaskAnalysis};
use sdk::task::TaskAnalysisReason as Reason;
use share::config::{
    domain::{driver_kind::DriverKind, snapshot::ConfigSnapshot},
    scoring::ScoringBackend,
    task::TaskMode,
};

// 使用解析后的实际 host，禁止 userinfo、后缀伪装和未授权的内网地址。
fn endpoint_allowed(raw: &str, cloud: bool) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let local = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return false,
    };
    local || cloud
}

/// Composition 与请求入口共享授权规则。Task 停用不会影响其余评分场景。
pub fn task_scoring_enabled(snapshot: &ConfigSnapshot) -> bool {
    let task = snapshot.task();
    let scoring = snapshot.scoring();
    if !scoring.enabled
        || !(task.mode == TaskMode::SystemOne
            || (task.mode == TaskMode::Auto && task.allow_systemone))
    {
        return false;
    }
    let endpoint = match scoring.backend {
        ScoringBackend::Local => {
            return endpoint_allowed(&scoring.resolve_http_endpoint(), task.allow_cloud)
        }
        ScoringBackend::Bailian => scoring.bailian.resolve_endpoint(),
        ScoringBackend::Volcengine => scoring.volcengine.resolve_endpoint(),
    };
    task.allow_cloud && endpoint.is_ok_and(|url| endpoint_allowed(&url, task.allow_cloud))
}

fn llm(snapshot: &ConfigSnapshot) -> Result<AnalysisBackend, Reason> {
    let policy = snapshot.task();
    let selection = policy.model.as_deref().ok_or(Reason::MissingModel)?;
    let model = snapshot
        .resolve_model_selection(selection)
        .map_err(|_| Reason::MissingModel)?;
    let source = &model.source_config;
    let driver = DriverKind::parse(&model.driver).ok_or(Reason::Unavailable)?;
    let endpoint = source.final_url.as_deref().unwrap_or(&source.base_url);
    if !endpoint_allowed(endpoint, policy.allow_cloud) {
        return Err(Reason::Unauthorized);
    }
    if (source.api_key.trim().is_empty() && driver != DriverKind::Ollama)
        || model.model.id.trim().is_empty()
    {
        return Err(Reason::Unavailable);
    }
    Ok(AnalysisBackend::Llm(Box::new(model)))
}

impl TaskAnalysis {
    fn scoring(&self, snapshot: &ConfigSnapshot) -> Result<AnalysisBackend, Reason> {
        if !task_scoring_enabled(snapshot) {
            return Err(Reason::Unauthorized);
        }
        self.scoring_binding
            .port(snapshot.scoring())
            .map(AnalysisBackend::SystemOne)
            .ok_or(Reason::Unavailable)
    }

    // 查询允许显示受限的评分能力。两次输入检查都必须在返回后端前验证候选资格。
    pub(super) fn for_input(
        &self,
        snapshot: &ConfigSnapshot,
        candidates: bool,
        usage: &super::Usage,
        input: u32,
    ) -> Result<AnalysisBackend, Reason> {
        let backend = self.select(snapshot, candidates, usage, input)?;
        if !candidates && matches!(backend, AnalysisBackend::SystemOne(_)) {
            return Err(Reason::ScoringOnly);
        }
        Ok(backend)
    }

    pub(super) fn select(
        &self,
        snapshot: &ConfigSnapshot,
        candidates: bool,
        usage: &super::Usage,
        input: u32,
    ) -> Result<AnalysisBackend, Reason> {
        let policy = snapshot.task();
        match policy.mode {
            TaskMode::Off => Err(Reason::Disabled),
            TaskMode::Llm => llm(snapshot),
            TaskMode::SystemOne => self.scoring(snapshot),
            TaskMode::Auto => {
                let scoring = self.scoring(snapshot);
                if !policy.allow_llm {
                    return scoring;
                }
                // 既有候选优先评分。仅在派发前比较两个后端的输入窗口和会话余量。
                let fits = |backend: &AnalysisBackend| {
                    let (window, output) = backend.limits(snapshot);
                    input <= window && usage.fits_budget(policy, input, output)
                };
                let can_score = scoring.as_ref().is_ok_and(fits);
                if candidates && can_score {
                    return scoring;
                }
                match llm(snapshot) {
                    // 自由文本超过实际窗口时由派发入口返回 InputLimit，不能改发评分。
                    Ok(model) if can_score && model.limits(snapshot).0 == 0 => scoring,
                    Err(_) if scoring.is_ok() => scoring,
                    model => model,
                }
            }
        }
    }
}
