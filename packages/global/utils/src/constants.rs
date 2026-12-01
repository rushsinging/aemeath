/// cwd-gone 归因文案的稳定前缀：runtime 用它把「环境失效」与「脚本自身
/// 失败」区分开（前者给一次修复机会，后者走通用重试）。
pub(crate) const CWD_GONE_MESSAGE_PREFIX: &str = "工作目录已不存在";
