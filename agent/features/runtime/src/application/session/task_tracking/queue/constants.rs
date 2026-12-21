pub(super) const MEMORY_ENTRY_LIMIT: usize = 64;
pub(super) const MAX_IDENTIFIER_BYTES: usize = 256;
pub(super) const MAX_EVENT_BYTES: usize = 768;
pub(super) const MAX_SUMMARY_BYTES: usize = crate::application::constants::SUMMARY_BYTES;
/// Include JSON escaping and fixed field names in the on-disk upper bound.
pub(super) const MAX_RECORD_BYTES: usize = 12_288;
