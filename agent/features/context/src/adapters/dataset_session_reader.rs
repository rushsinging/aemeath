use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use storage::{
    AtomicDatasetPort, DatasetKeyData, DatasetMemberData, DatasetReadOutcomeData, GenerationData,
    SafePathSegmentData,
};

use crate::adapters::{
    AtomicBlobSessionStore, DatasetCanonicalSessionWriter, LegacySessionDecoder,
};
use crate::application::{SessionLoadError, SessionPersistenceService};
use crate::domain::session::{
    session_project_dir, CanonicalSession, CommittedRunSlice, DisplayHistoryStepIndexData,
    DisplayHistoryStepWindowData, RunStepCursor, SessionGenerationCodec, SessionGenerationManifest,
    SessionGenerationWireError, SessionHistory, SessionStepMember, SessionStepReference,
};

pub struct PreparedDatasetResume {
    pub active_session: CanonicalSession,
    pub display_history: DisplayHistoryStepIndexData,
    pub(crate) parent_run_cleared: bool,
}

/// dataset 读取候选 key：project 目录段存在时先探测 scoped 两段 key，
/// 再退回平铺（迁移期兼容）；无目录段时仅平铺。
fn dataset_read_candidates(
    project_dir: Option<&SafePathSegmentData>,
    session_id: &str,
) -> Result<Vec<DatasetKeyData>, SessionGenerationWireError> {
    let mut candidates = Vec::new();
    if let Some(project_dir) = project_dir {
        candidates.push(
            super::dataset_session_writer::session_dataset_key_scoped(project_dir, session_id)
                .map_err(storage_error)?,
        );
    }
    candidates.push(
        super::dataset_session_writer::session_dataset_key(session_id).map_err(storage_error)?,
    );
    Ok(candidates)
}

/// legacy blob 读取候选 persistence：scoped（迁移后）→ 平铺（历史 key 无
/// 后缀）→ 平铺带 `.json` 后缀（更早版本写出的 `<id>.json` 文件）。
/// 调用方按序探测，第一个 load 成功者胜出。
fn legacy_blob_persistence_candidates(
    blob: Arc<dyn storage::AtomicBlobPort>,
    project_dir: Option<&SafePathSegmentData>,
    session_id: &str,
) -> Result<Vec<SessionPersistenceService>, SessionGenerationWireError> {
    let build = |segments: Vec<String>| -> Result<_, String> {
        let store = AtomicBlobSessionStore::from_key_segments(Arc::clone(&blob), segments)
            .map_err(|error| error.to_string())?;
        Ok(SessionPersistenceService::new(
            Arc::new(store),
            Arc::new(LegacySessionDecoder),
        ))
    };
    let mut candidate_names: Vec<String> = Vec::new();
    if let Some(project_dir) = project_dir {
        candidate_names.push(format!("{}/{}", project_dir.as_str(), session_id));
    }
    candidate_names.push(session_id.to_string());
    candidate_names.push(format!("{session_id}.json"));
    candidate_names
        .into_iter()
        .map(|raw_key| build(parse_blob_segments(&raw_key)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(SessionGenerationWireError::InvalidManifest)
}

fn parse_blob_segments(raw_key: &str) -> Vec<String> {
    raw_key.split('/').map(str::to_string).collect()
}

pub(crate) struct DatasetSessionReader {
    dataset: Arc<dyn AtomicDatasetPort>,
    legacy_blob: Option<Arc<dyn storage::AtomicBlobPort>>,
    parent_run: Option<String>,
}

impl DatasetSessionReader {
    /// 只读当前代历史索引，校验子会话归属时不加载父运行正文。
    pub(crate) fn for_parent_run(&self, run_id: &str) -> Self {
        Self {
            dataset: self.dataset.clone(),
            legacy_blob: self.legacy_blob.clone(),
            parent_run: Some(run_id.to_owned()),
        }
    }

    pub fn new(
        dataset: Arc<dyn AtomicDatasetPort>,
        legacy_blob: Option<Arc<dyn storage::AtomicBlobPort>>,
    ) -> Self {
        Self {
            dataset,
            legacy_blob,
            parent_run: None,
        }
    }

    pub async fn load(
        &self,
        project_dir: Option<&SafePathSegmentData>,
        session_id: &str,
    ) -> Result<CanonicalSession, SessionGenerationWireError> {
        self.load_for_resume(project_dir, session_id)
            .await
            .map(|prepared| prepared.active_session)
    }

    /// 按已知 dataset key 精确读取（sub run 子空间回查用；不参与 session 枚举）。
    pub(crate) async fn inspect_key(
        &self,
        dataset_key: &DatasetKeyData,
    ) -> Result<PreparedDatasetResume, SessionGenerationWireError> {
        let manifest_name = safe_member_name(SessionGenerationManifest::manifest_member_name())?;
        let primary_manifest = self
            .dataset
            .read_consistent(dataset_key, std::slice::from_ref(&manifest_name))
            .await
            .map_err(storage_error)?;
        if matches!(primary_manifest, DatasetReadOutcomeData::NotFound) {
            return Err(SessionGenerationWireError::NotFound);
        }
        self.decode_with_previous_fallback(dataset_key, primary_manifest, &manifest_name)
            .await
    }

    /// 按 project 分目录布局加载：优先探测 `<project-dir>/<id>.dataset`，
    /// 未命中再退回平铺 `<id>.dataset`，最后回退 legacy blob（兼容迁移期）。
    pub async fn load_for_resume(
        &self,
        project_dir: Option<&SafePathSegmentData>,
        session_id: &str,
    ) -> Result<PreparedDatasetResume, SessionGenerationWireError> {
        self.read_resume(project_dir, session_id, true).await
    }

    /// 只读检查父会话，不迁移旧版存档。
    pub(crate) async fn inspect_for_resume(
        &self,
        project_dir: Option<&SafePathSegmentData>,
        session_id: &str,
    ) -> Result<PreparedDatasetResume, SessionGenerationWireError> {
        self.read_resume(project_dir, session_id, false).await
    }

    async fn read_resume(
        &self,
        project_dir: Option<&SafePathSegmentData>,
        session_id: &str,
        migrate: bool,
    ) -> Result<PreparedDatasetResume, SessionGenerationWireError> {
        let started = Instant::now();
        let manifest_name = safe_member_name(SessionGenerationManifest::manifest_member_name())?;
        let candidate_keys = dataset_read_candidates(project_dir, session_id)?;
        for dataset_key in &candidate_keys {
            let primary_manifest = match self
                .dataset
                .read_consistent(dataset_key, std::slice::from_ref(&manifest_name))
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return Err(storage_error(error)),
            };
            if matches!(primary_manifest, DatasetReadOutcomeData::NotFound) {
                continue;
            }
            log::debug!(
                target: crate::LOG_TARGET,
                "session_resume dataset_manifest_loaded session_id={} elapsed_ms={}",
                session_id,
                started.elapsed().as_secs_f64() * 1000.0
            );
            let prepared = self
                .decode_with_previous_fallback(dataset_key, primary_manifest, &manifest_name)
                .await?;
            if project_dir.is_some_and(|dir| {
                session_project_dir(&prepared.active_session).as_ref() != Some(dir)
            }) {
                continue;
            }
            return Ok(prepared);
        }
        self.read_legacy(project_dir, session_id, migrate).await
    }

    /// primary 解码失败时回退 previous generation；future version 直接上抛。
    async fn decode_with_previous_fallback(
        &self,
        dataset_key: &DatasetKeyData,
        primary_manifest: DatasetReadOutcomeData,
        manifest_name: &SafePathSegmentData,
    ) -> Result<PreparedDatasetResume, SessionGenerationWireError> {
        match self
            .decode_generation(dataset_key, GenerationData::Primary, primary_manifest)
            .await
        {
            Ok(session) => Ok(session),
            // 锁超时无法说明当前版本损坏，不可借此读回上一代的旧配置。
            Err(
                primary_error @ (SessionGenerationWireError::UnsupportedFutureVersion { .. }
                | SessionGenerationWireError::Unavailable(_)),
            ) => Err(primary_error),
            // 当前代的清空边界无法验证时，历史回查不能退到清空前的旧代。
            Err(primary_error) if self.parent_run.is_some() => Err(primary_error),
            Err(primary_error) => {
                let previous_manifest = self
                    .dataset
                    .read_previous(dataset_key, std::slice::from_ref(manifest_name))
                    .await
                    .map_err(storage_error)?;
                match self
                    .decode_generation(dataset_key, GenerationData::Previous, previous_manifest)
                    .await
                {
                    Ok(session) => Ok(session),
                    Err(_) => Err(primary_error),
                }
            }
        }
    }

    pub async fn load_display_history_steps(
        &self,
        project_dir: Option<&SafePathSegmentData>,
        session_id: &str,
        generation_revision: u64,
        member_names: &[String],
    ) -> Result<DisplayHistoryStepWindowData, SessionGenerationWireError> {
        let manifest_name = safe_member_name(SessionGenerationManifest::manifest_member_name())?;
        let candidate_keys = dataset_read_candidates(project_dir, session_id)?;
        for dataset_key in &candidate_keys {
            let manifest_outcome = self
                .dataset
                .read_consistent(dataset_key, std::slice::from_ref(&manifest_name))
                .await
                .map_err(storage_error)?;
            if matches!(manifest_outcome, DatasetReadOutcomeData::NotFound) {
                continue;
            }
            return match self
                .decode_display_history_steps(
                    dataset_key,
                    project_dir,
                    session_id,
                    generation_revision,
                    member_names,
                    manifest_outcome,
                    &manifest_name,
                )
                .await
            {
                Ok(window) => Ok(window),
                Err(SessionGenerationWireError::NotFound) => continue,
                Err(error) => Err(error),
            };
        }
        Err(SessionGenerationWireError::InvalidManifest(
            "Session generation 不存在".to_string(),
        ))
    }

    async fn decode_display_history_steps(
        &self,
        dataset_key: &DatasetKeyData,
        project_dir: Option<&SafePathSegmentData>,
        session_id: &str,
        generation_revision: u64,
        member_names: &[String],
        manifest_outcome: DatasetReadOutcomeData,
        _manifest_name: &SafePathSegmentData,
    ) -> Result<DisplayHistoryStepWindowData, SessionGenerationWireError> {
        let DatasetReadOutcomeData::Found(manifest_read) = manifest_outcome else {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session generation 不存在".to_string(),
            ));
        };
        let manifest =
            SessionGenerationCodec::decode_manifest(only_member_bytes(manifest_read.members())?)?;
        if manifest.session_id() != session_id {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session generation identity 与请求不一致".to_string(),
            ));
        }
        if let Some(project_dir) = project_dir {
            let owner = super::dataset_session_writer::dataset_project_dir(
                &self.dataset,
                dataset_key,
                manifest_read.revision(),
                session_id,
                manifest.state_member_name(),
                manifest.metadata_member_name(),
            )
            .await?;
            if owner.as_ref() != Some(project_dir) {
                return Err(SessionGenerationWireError::NotFound);
            }
        }
        // metadata-only bump（如 session.metadata.model）会推进 generation；
        // 请求 revision 落后时仅允许跟随内容未变的元数据更新，clear/compact/
        // append 等可见语义变化必须报 stale，避免把旧窗口漂移到新代。
        let resolved_revision = if manifest.revision() == generation_revision {
            generation_revision
        } else if generation_revision < manifest.revision() {
            if self
                .generation_change_is_metadata_only(
                    dataset_key,
                    session_id,
                    generation_revision,
                    &manifest,
                )
                .await?
            {
                log::info!(
                    target: crate::LOG_TARGET,
                    "display history follows newer generation: session={session_id} expected={generation_revision} actual={}",
                    manifest.revision()
                );
                manifest.revision()
            } else {
                return Err(SessionGenerationWireError::StaleDisplayHistory {
                    expected_revision: generation_revision,
                    actual_revision: manifest.revision(),
                });
            }
        } else {
            return Err(SessionGenerationWireError::StaleDisplayHistory {
                expected_revision: generation_revision,
                actual_revision: manifest.revision(),
            });
        };
        let references_by_name = manifest
            .steps()
            .iter()
            .map(|reference| (reference.member_name(), reference.cursor()))
            .collect::<HashMap<_, _>>();
        let safe_names = member_names
            .iter()
            .map(|name| {
                if !references_by_name.contains_key(name.as_str()) {
                    return Err(SessionGenerationWireError::InvalidManifest(format!(
                        "display history member 不属于当前 generation：{name}"
                    )));
                }
                safe_member_name(name)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let outcome = self
            .dataset
            .read_consistent(dataset_key, &safe_names)
            .await
            .map_err(storage_error)?;
        let DatasetReadOutcomeData::Found(read) = outcome else {
            return Err(SessionGenerationWireError::InvalidManifest(
                "display history member 缺失".to_string(),
            ));
        };
        let members_by_name = read
            .members()
            .iter()
            .map(|member| (member.name().as_str(), member.bytes()))
            .collect::<HashMap<_, _>>();
        let steps = member_names
            .iter()
            .map(|name| {
                let bytes = members_by_name.get(name.as_str()).ok_or_else(|| {
                    SessionGenerationWireError::InvalidManifest(format!(
                        "display history member 缺失：{name}"
                    ))
                })?;
                let member = SessionGenerationCodec::decode_step(bytes)?;
                if references_by_name.get(name.as_str()).copied() != Some(member.cursor()) {
                    return Err(SessionGenerationWireError::InvalidManifest(
                        "display history member identity 不一致".to_string(),
                    ));
                }
                Ok(member)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(DisplayHistoryStepWindowData::new(
            session_id,
            resolved_revision,
            steps,
        ))
    }

    /// 判断 requested → current 是否仅为紧随一次的 metadata-only generation bump：
    /// manifest steps 与 state 成员字节均未变化。clear/compact/append 会改变
    /// state 或 steps，必须返回 false。
    async fn generation_change_is_metadata_only(
        &self,
        dataset_key: &DatasetKeyData,
        session_id: &str,
        requested_revision: u64,
        manifest: &SessionGenerationManifest,
    ) -> Result<bool, SessionGenerationWireError> {
        let Some(previous_revision) = requested_revision.checked_add(1) else {
            return Ok(false);
        };
        if manifest.revision() != previous_revision {
            return Ok(false);
        }
        let manifest_name = safe_member_name(SessionGenerationManifest::manifest_member_name())?;
        let previous_outcome = self
            .dataset
            .read_previous(dataset_key, std::slice::from_ref(&manifest_name))
            .await
            .map_err(storage_error)?;
        let DatasetReadOutcomeData::Found(previous_read) = previous_outcome else {
            return Ok(false);
        };
        let previous_manifest =
            SessionGenerationCodec::decode_manifest(only_member_bytes(previous_read.members())?)?;
        if previous_manifest.session_id() != session_id
            || previous_manifest.revision() != requested_revision
            || previous_manifest.steps() != manifest.steps()
        {
            return Ok(false);
        }
        let previous_state_name = safe_member_name(previous_manifest.state_member_name())?;
        let current_state_name = safe_member_name(manifest.state_member_name())?;
        let previous_state_outcome = self
            .dataset
            .read_previous(dataset_key, std::slice::from_ref(&previous_state_name))
            .await
            .map_err(storage_error)?;
        let current_state_outcome = self
            .dataset
            .read_consistent(dataset_key, std::slice::from_ref(&current_state_name))
            .await
            .map_err(storage_error)?;
        let (
            DatasetReadOutcomeData::Found(previous_state),
            DatasetReadOutcomeData::Found(current_state),
        ) = (previous_state_outcome, current_state_outcome)
        else {
            return Ok(false);
        };
        Ok(only_member_bytes(previous_state.members())?
            == only_member_bytes(current_state.members())?)
    }

    async fn read_legacy(
        &self,
        project_dir: Option<&SafePathSegmentData>,
        session_id: &str,
        migrate: bool,
    ) -> Result<PreparedDatasetResume, SessionGenerationWireError> {
        let Some(blob) = &self.legacy_blob else {
            // dataset 全部候选未命中且没有 legacy 存储可回退：会话不存在，
            // NEVER 伪装成 manifest 损坏。
            return Err(SessionGenerationWireError::NotFound);
        };
        let candidates =
            legacy_blob_persistence_candidates(Arc::clone(blob), project_dir, session_id)?;
        let mut loaded_session = None;
        let mut last_error: Option<SessionLoadError> = None;
        for persistence in candidates {
            match persistence.load().await {
                Ok(session) => {
                    if project_dir
                        .is_some_and(|dir| session_project_dir(&session).as_ref() != Some(dir))
                    {
                        continue;
                    }
                    loaded_session = Some(session);
                    break;
                }
                Err(error) => last_error = Some(error),
            }
        }
        let session = match loaded_session {
            Some(session) => session,
            None => {
                return Err(match last_error {
                    Some(SessionLoadError::NotFound) => SessionGenerationWireError::NotFound,
                    Some(error) => SessionGenerationWireError::InvalidManifest(error.to_string()),
                    None => SessionGenerationWireError::NotFound,
                });
            }
        };
        if migrate {
            DatasetCanonicalSessionWriter::new(Arc::clone(&self.dataset))
                .save_initial(&session)
                .await
                .map_err(SessionGenerationWireError::Unavailable)?;
        }
        let manifest = SessionGenerationManifest::new(
            session.id.clone(),
            session.revision,
            session
                .run_slices
                .iter()
                .flat_map(|slice| {
                    slice
                        .steps
                        .iter()
                        .map(|step| crate::domain::session::RunStepCursor {
                            run_id: slice.run_id.clone(),
                            step_id: step.step_id.clone(),
                        })
                })
                .collect(),
        )?
        .with_step_metadata(
            &session
                .run_slices
                .iter()
                .flat_map(|slice| {
                    slice.steps.iter().map(|step| {
                        crate::domain::session::SessionStepMember::new(
                            crate::domain::session::RunStepCursor {
                                run_id: slice.run_id.clone(),
                                step_id: step.step_id.clone(),
                            },
                            step.clone(),
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
        )?;
        let mut session = session;
        let display_history = if self.parent_run.is_some() {
            visible_steps_after_boundaries(&manifest, None, session.cleared_after.as_ref())?;
            session.run_slices = SessionHistory::from_slices(Vec::new());
            DisplayHistoryStepIndexData::from_manifest_after_clear(
                &manifest,
                session.cleared_after.as_ref(),
            )
        } else {
            DisplayHistoryStepIndexData::from_session_and_manifest(&session, &manifest)
        };
        Ok(PreparedDatasetResume {
            display_history,
            parent_run_cleared: parent_run_cleared(
                &manifest,
                session.cleared_after.as_ref(),
                self.parent_run.as_deref(),
            ),
            active_session: session,
        })
    }

    async fn decode_generation(
        &self,
        dataset_key: &DatasetKeyData,
        generation: GenerationData,
        manifest_read: DatasetReadOutcomeData,
    ) -> Result<PreparedDatasetResume, SessionGenerationWireError> {
        let DatasetReadOutcomeData::Found(manifest_read) = manifest_read else {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session generation 不存在".to_string(),
            ));
        };
        let manifest_bytes = only_member_bytes(manifest_read.members())?;
        let manifest = SessionGenerationCodec::decode_manifest(manifest_bytes)?;
        // dataset key 可能带 project 目录段（两段）；identity 恒对应最后一段。
        if format!("{}.dataset", manifest.session_id())
            != dataset_key
                .segments()
                .last()
                .map(SafePathSegmentData::as_str)
                .unwrap_or_default()
        {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session generation identity 与数据集键不一致".to_string(),
            ));
        }

        let base_names = vec![
            safe_member_name(manifest.state_member_name())?,
            safe_member_name(manifest.metadata_member_name())?,
        ];
        let base_outcome = match generation {
            GenerationData::Primary => self.dataset.read_consistent(dataset_key, &base_names).await,
            GenerationData::Previous => self.dataset.read_previous(dataset_key, &base_names).await,
        }
        .map_err(storage_error)?;
        let DatasetReadOutcomeData::Found(base_read) = base_outcome else {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session state 或 metadata member 缺失".to_string(),
            ));
        };
        let base_members = base_read.members();
        let base_by_name = base_members
            .iter()
            .map(|member| (member.name().as_str(), member.bytes()))
            .collect::<HashMap<_, _>>();
        let state = SessionGenerationCodec::decode_state(
            base_by_name
                .get(manifest.state_member_name())
                .ok_or_else(|| {
                    SessionGenerationWireError::InvalidManifest(
                        "Session state member 缺失".to_string(),
                    )
                })?,
        )?;
        let metadata = SessionGenerationCodec::decode_metadata(
            base_by_name
                .get(manifest.metadata_member_name())
                .ok_or_else(|| {
                    SessionGenerationWireError::InvalidManifest(
                        "Session metadata member 缺失".to_string(),
                    )
                })?,
        )?;
        if state.session_id() != manifest.session_id()
            || metadata.session_id() != manifest.session_id()
            || metadata.revision() != manifest.revision()
        {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session state 与 generation manifest 不一致".to_string(),
            ));
        }
        let cleared_after = state.cleared_after();
        let active_start = if self.parent_run.is_none() {
            state.compact_start_at()
        } else {
            None
        };
        let (mut visible_steps, placement) =
            visible_steps_after_boundaries(&manifest, active_start, cleared_after)?;
        if self.parent_run.is_some() {
            visible_steps.clear();
        }
        let sources = if self.parent_run.is_none() {
            state.compact_sources(&manifest)
        } else {
            Vec::new()
        };
        let active_names = visible_steps
            .iter()
            .chain(&sources)
            .map(|step| safe_member_name(step.member_name()))
            .collect::<Result<Vec<_>, _>>()?;
        let active_outcome = match generation {
            GenerationData::Primary => {
                self.dataset
                    .read_consistent(dataset_key, &active_names)
                    .await
            }
            GenerationData::Previous => {
                self.dataset.read_previous(dataset_key, &active_names).await
            }
        }
        .map_err(storage_error)?;
        let DatasetReadOutcomeData::Found(active_read) = active_outcome else {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session active step member 缺失".to_string(),
            ));
        };
        if manifest_read.revision() != base_read.revision()
            || base_read.revision() != active_read.revision()
        {
            return Err(SessionGenerationWireError::InvalidManifest(
                "回查期间会话已更新，请重新读取".to_owned(),
            ));
        }
        let display_history =
            DisplayHistoryStepIndexData::from_manifest_after_clear(&manifest, cleared_after);
        log::debug!(
            target: crate::LOG_TARGET,
            "session_resume members_requested session_id={} generation={:?} steps={} active_steps={} members={}",
            manifest.session_id(),
            generation,
            manifest.steps().len(),
            active_names.len(),
            base_members.len() + active_read.members().len()
        );
        let history = assemble_history(visible_steps, active_read.members())?;
        let parent_run_cleared =
            parent_run_cleared(&manifest, cleared_after, self.parent_run.as_deref());
        let mut active_session = state.into_session(metadata, history);
        if let Some(marker) = active_session
            .compact
            .as_mut()
            .filter(|m| !m.tool_history.is_empty())
        {
            let evidence = assemble_history(sources, active_read.members())?;
            marker
                .tool_history
                .verify_sources(&mut marker.summary, &evidence);
        }
        if placement == ClearBoundaryPlacement::TrimmedAway {
            // 全量重写已裁剪旧边界，下一次正常提交将移除失效的游标。
            log::warn!(target: crate::LOG_TARGET, "session_resume_clear_boundary_trimmed session_id={}", active_session.id);
            active_session.cleared_after = None;
        }
        if let Some(blob) = self
            .legacy_blob
            .as_ref()
            .filter(|_| self.parent_run.is_none())
        {
            crate::adapters::accepted_input_ledger::AtomicBlobAcceptedInputLedger::new(
                Arc::clone(blob),
                manifest.session_id(),
            )
            .map_err(SessionGenerationWireError::InvalidManifest)?
            .overlay(&mut active_session)
            .await
            .map_err(SessionGenerationWireError::InvalidManifest)?;
        }
        Ok(PreparedDatasetResume {
            active_session,
            display_history,
            parent_run_cleared,
        })
    }
}

fn parent_run_cleared(
    manifest: &SessionGenerationManifest,
    cleared_after: Option<&RunStepCursor>,
    target: Option<&str>,
) -> bool {
    let (Some(boundary), Some(target)) = (cleared_after, target) else {
        return false;
    };
    let matches = |cursor: &RunStepCursor| cursor.run_id == target;
    if matches(boundary) {
        return true;
    }
    let steps = manifest.steps();
    steps
        .iter()
        .position(|step| step.cursor() == boundary)
        .is_some_and(|end| steps.iter().take(end).any(|step| matches(step.cursor())))
}

/// clear 边界相对当前 generation manifest 的位置。
///
/// `TrimmedAway` 是 compact 裁剪 + 全量重写后的合法状态：边界之前的 step 已
/// 不在 manifest steps 中，边界对活动会话不可表达。只有边界落在 steps 区间
/// 内部却缺失时才视为数据撕裂。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClearBoundaryPlacement {
    /// 从未 `/clear`。
    Absent,
    /// 命中 manifest steps：可见 steps 为边界之后的部分。
    Hit,
    /// 边界早于 manifest 首步（或 manifest 无 step）：边界之前的 step 已被裁剪。
    TrimmedAway,
}

/// 按时间顺序比较两个 step cursor：两种标识均为时间有序，可字典序比较。
fn cursor_precedes(left: &RunStepCursor, right: &RunStepCursor) -> bool {
    (left.run_id.as_str(), left.step_id.as_str()) < (right.run_id.as_str(), right.step_id.as_str())
}

/// 按可见边界（compact 起点 + `/clear` 逻辑断点）过滤 manifest steps：
/// 取两边界中更晚者之后的 step 引用，供 active 成员加载使用。
/// clear 边界必须可定位到当前 generation manifest，否则视为数据不一致。
fn visible_steps_after_boundaries<'a>(
    manifest: &'a SessionGenerationManifest,
    active_start: Option<&RunStepCursor>,
    cleared_after: Option<&RunStepCursor>,
) -> Result<(Vec<&'a SessionStepReference>, ClearBoundaryPlacement), SessionGenerationWireError> {
    let (steps_after_clear, placement): (Vec<&SessionStepReference>, ClearBoundaryPlacement) =
        match cleared_after {
            Some(cleared) => match manifest
                .steps()
                .iter()
                .position(|step| step.cursor() == cleared)
            {
                Some(position) => (
                    manifest.steps().iter().skip(position + 1).collect(),
                    ClearBoundaryPlacement::Hit,
                ),
                None if manifest
                    .steps()
                    .first()
                    .is_none_or(|head| cursor_precedes(cleared, head.cursor())) =>
                {
                    (
                        manifest.steps().iter().collect(),
                        ClearBoundaryPlacement::TrimmedAway,
                    )
                }
                None => {
                    return Err(SessionGenerationWireError::InvalidManifest(
                        "Session clear 边界不在此 generation manifest 中".to_string(),
                    ))
                }
            },
            None => (
                manifest.steps().iter().collect(),
                ClearBoundaryPlacement::Absent,
            ),
        };
    let visible = steps_after_clear
        .into_iter()
        .skip_while(|step| {
            active_start.is_some_and(|start| {
                step.cursor().run_id != start.run_id || step.cursor().step_id != start.step_id
            })
        })
        .collect();
    Ok((visible, placement))
}

fn assemble_history(
    visible_steps: Vec<&SessionStepReference>,
    members: &[DatasetMemberData],
) -> Result<SessionHistory, SessionGenerationWireError> {
    let members_by_name = members
        .iter()
        .map(|member| (member.name().as_str(), member.bytes()))
        .collect::<HashMap<_, _>>();
    let mut slices = Vec::<CommittedRunSlice>::new();
    for reference in visible_steps {
        let Some(bytes) = members_by_name.get(reference.member_name()) else {
            return Err(SessionGenerationWireError::InvalidManifest(format!(
                "Session step member 缺失：{}",
                reference.member_name()
            )));
        };
        let member: SessionStepMember = SessionGenerationCodec::decode_step(bytes)?;
        if member.cursor() != reference.cursor() {
            return Err(SessionGenerationWireError::InvalidManifest(
                "Session step reference 与 member identity 不一致".to_string(),
            ));
        }
        if let Some(slice) = slices
            .last_mut()
            .filter(|slice| slice.run_id == member.cursor().run_id)
        {
            slice.steps.push(member.step().clone());
        } else {
            slices.push(CommittedRunSlice::new(
                member.cursor().run_id.clone(),
                vec![member.step().clone()],
            ));
        }
    }
    Ok(SessionHistory::from_slices(slices))
}

fn only_member_bytes(members: &[DatasetMemberData]) -> Result<&[u8], SessionGenerationWireError> {
    if members.len() != 1 {
        return Err(SessionGenerationWireError::InvalidManifest(
            "Session generation manifest member 缺失".to_string(),
        ));
    }
    Ok(members[0].bytes())
}

fn safe_member_name(name: &str) -> Result<SafePathSegmentData, SessionGenerationWireError> {
    SafePathSegmentData::from_str(name).map_err(storage_error)
}

pub(super) fn storage_error(error: share::error::DomainError) -> SessionGenerationWireError {
    if error.category() == share::error::ErrorCategory::Unavailable {
        return SessionGenerationWireError::Unavailable(error.to_string());
    }
    SessionGenerationWireError::InvalidManifest(error.to_string())
}
