//! 评分请求只发往装配时选定的端点。禁止 307/308 将原始输入转发给其他服务。
use crate::domain::error::{ScoringUnavailable, UnavailableKind};

#[derive(Debug, Clone)]
pub(super) struct ScoringHttp(Option<reqwest::Client>);

impl ScoringHttp {
    pub(super) fn new(builder: reqwest::ClientBuilder) -> Self {
        // 构造失败也不能退回允许重定向的默认客户端。
        Self(
            builder
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok(),
        )
    }

    pub(super) fn post(
        &self,
        endpoint: &str,
    ) -> Result<reqwest::RequestBuilder, ScoringUnavailable> {
        self.0
            .as_ref()
            .map(|client| client.post(endpoint))
            .ok_or_else(|| {
                ScoringUnavailable::new(UnavailableKind::Client, "评分 HTTP 客户端初始化失败")
            })
    }
}
