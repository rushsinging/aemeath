//! 先只读确认来源和偏好，再执行唯一一次打开。派发后的错误和超时不能触发第二次打开。

use std::process::Stdio;

use serde_json::{json, Value};
use tokio::process::Command;
use url::Url;
use uuid::Uuid;

use super::constants::{CMUX_CLI, OPEN_COMMAND_TIMEOUT};
use super::effect::LinkOpener;
use super::open_target::{interpret_open_output, OpenTarget};

#[derive(Clone, Copy)]
struct CmuxSource {
    workspace: Uuid,
    surface: Uuid,
}

impl CmuxSource {
    fn parse(workspace: &str, surface: &str) -> Option<Self> {
        Some(Self {
            workspace: workspace.parse().ok()?,
            surface: surface.parse().ok()?,
        })
    }

    fn matches(self, identity: &Value) -> bool {
        let caller = &identity["caller"];
        let id = |key: &str| caller[key].as_str()?.parse::<Uuid>().ok();
        identity["app"] == "cmux"
            && identity["bundle_identifier"] == "com.cmuxterm.app"
            && caller["surface_type"] == "terminal"
            && id("workspace_id") == Some(self.workspace)
            && id("surface_id") == Some(self.surface)
    }

    async fn detect() -> Option<Self> {
        if !cfg!(target_os = "macos") || !std::path::Path::new(CMUX_CLI).is_file() {
            return None;
        }
        let workspace = std::env::var("CMUX_WORKSPACE_ID").ok()?;
        let surface = std::env::var("CMUX_SURFACE_ID")
            .or_else(|_| std::env::var("CMUX_PANEL_ID"))
            .ok()?;
        let source = Self::parse(&workspace, &surface)?;
        let mut command = cmux_command();
        command.args([
            "identify",
            "--workspace",
            &source.workspace.to_string(),
            "--surface",
            &source.surface.to_string(),
        ]);
        let bytes = run(command).await.ok()?;
        let identity: Value = serde_json::from_slice(&bytes).ok()?;
        source.matches(&identity).then_some(source)
    }

    fn request(self, target: &OpenTarget) -> Option<(&'static str, Value)> {
        let mut params = json!({
            "workspace_id": self.workspace.to_string(),
            "surface_id": self.surface.to_string(),
            "focus": false,
        });
        let url = match target {
            OpenTarget::Url(url) => url.clone(),
            OpenTarget::Local { resolved, .. } => {
                // cmux open 对目录会新建工作区。目录继续交给系统文件管理器。
                if !resolved.is_file() {
                    return None;
                }
                if !resolved
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm")
                    })
                {
                    params["paths"] = json!([resolved.to_str()?]);
                    return Some(("file.open", params));
                }
                Url::from_file_path(resolved).ok()?.to_string()
            }
        };
        params["url"] = Value::String(url);
        params["respect_external_open_rules"] = Value::Bool(true);
        Some(("browser.open_split", params))
    }
}

fn opener_command(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

fn cmux_command() -> Command {
    let mut command = opener_command(CMUX_CLI);
    command.args(["--json", "--id-format", "uuids"]);
    command
}

// 与 cmux 的终端点击设置一致。域名过滤与应用内的外部打开规则分开处理。
fn browser_allowed(url: &str, preference: &str, hosts: &str) -> bool {
    if matches!(
        preference.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "off" | "no"
    ) {
        return false;
    }
    if hosts.trim().is_empty() || url.starts_with("file:") {
        return true;
    }
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    hosts.lines().map(str::trim).any(|pattern| {
        let wildcard = pattern.strip_prefix("*.");
        let Ok(domain) = url::Host::parse(wildcard.unwrap_or(pattern).trim_end_matches('.')) else {
            return false;
        };
        let domain = domain.to_string();
        host == domain || (wildcard.is_some() && host.ends_with(&format!(".{domain}")))
    })
}

async fn preference(key: &str) -> String {
    let mut command = opener_command("/usr/bin/defaults");
    command.args(["read", "com.cmuxterm.app", key]);
    // 未显式配置的键由 cmux 使用默认值（允许，域名不限）。
    String::from_utf8_lossy(&run(command).await.unwrap_or_default()).into_owned()
}

async fn route(target: &OpenTarget, opener: LinkOpener) -> Option<(&'static str, Value)> {
    if opener == LinkOpener::System {
        return None;
    }
    let request = CmuxSource::detect().await?.request(target)?;
    if let Some(url) = request.1["url"].as_str() {
        let (enabled, hosts) = tokio::join!(
            preference("browserOpenTerminalLinksInCmuxBrowser"),
            preference("browserHostWhitelist")
        );
        if !browser_allowed(url, &enabled, &hosts) {
            return None;
        }
    }
    Some(request)
}

fn system_command(os: &str, graphical: bool, arg: &str) -> Result<Command, String> {
    let executable = match os {
        "macos" => "/usr/bin/open",
        "linux" if graphical => "xdg-open",
        "linux" => return Err("无图形会话，无法使用 xdg-open".into()),
        _ => return Err("当前平台没有可用的打开器".into()),
    };
    let mut command = opener_command(executable);
    command.arg(arg);
    Ok(command)
}

// spawn 是派发边界。此后即便收到错误退出码，也无法排除打开器已经处理了请求。
async fn run(mut command: Command) -> Result<Vec<u8>, String> {
    let program = command
        .as_std()
        .get_program()
        .to_string_lossy()
        .into_owned();
    let start_error = |error| format!("无法启动 {program}：{error}");
    utils::configure_tokio_noninteractive(&mut command).map_err(start_error)?;
    let child = command.spawn().map_err(start_error)?;
    let output = tokio::time::timeout(OPEN_COMMAND_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("打开结果未知：{program} 响应超时"))?
        .map_err(|error| format!("打开结果未知：{program} {error}"))?;
    interpret_open_output(
        output.status.success(),
        output.status.code(),
        &output.stderr,
    )
    .map_err(|reason| format!("打开结果未知：{program} {reason}"))?;
    Ok(output.stdout)
}

async fn dispatch(
    target: &OpenTarget,
    request: Option<(&str, Value)>,
    os: &str,
    graphical: bool,
    execute: impl AsyncFnOnce(Command) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    if let Some((method, params)) = request {
        let mut command = cmux_command();
        command.args(["rpc", method, &params.to_string()]);
        let reply = execute(command).await?;
        let result: Value =
            serde_json::from_slice(&reply).map_err(|_| "打开结果未知：cmux 回执格式无效")?;
        if result["ok"] == false || !result["error"].is_null() {
            return Err("打开结果未知：cmux 返回错误".into());
        }
        if method == "browser.open_split" && result["opened_externally"] == true {
            return Ok(());
        }
        if result["workspace_id"]
            .as_str()
            .zip(params["workspace_id"].as_str())
            .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
            && result["surface_id"]
                .as_str()
                .is_some_and(|id| Uuid::parse_str(id).is_ok())
        {
            return Ok(());
        }
        return Err("打开结果未知：cmux 未确认打开目标".into());
    }
    let command = system_command(os, graphical, &target.spawn_arg())?;
    execute(command).await.map(|_| ())
}

pub(super) async fn open(target: &OpenTarget, opener: LinkOpener) -> Result<(), String> {
    #[cfg(windows)]
    if cfg!(windows) {
        let arg = target.spawn_arg();
        let task = tokio::task::spawn_blocking(move || windows_open(&arg));
        return tokio::time::timeout(OPEN_COMMAND_TIMEOUT, task)
            .await
            .map_err(|_| "打开结果未知：ShellExecuteW 响应超时")?
            .map_err(|err| format!("打开结果未知：{err}"))?
            .map_err(|err| format!("打开结果未知：{err}"));
    }
    let graphical = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|key| std::env::var(key).is_ok_and(|v| !v.trim().is_empty()));
    dispatch(
        target,
        route(target, opener).await,
        std::env::consts::OS,
        graphical,
        run,
    )
    .await
}

#[cfg(windows)]
fn windows_open(arg: &str) -> Result<(), String> {
    // 直接交给系统文件关联，不把 URL 或路径当作 cmd.exe 脚本。
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            operation: *const u16,
            file: *const u16,
            params: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }
    let file: Vec<_> = arg.encode_utf16().chain([0]).collect();
    let null = std::ptr::null();
    // SAFETY: file 在同步调用期间有效、以 NUL 结尾，其余可选指针均为空。
    let result = unsafe { ShellExecuteW(0, null, file.as_ptr(), null, null, 1) };
    if result > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW 错误 {result}"))
    }
}

#[cfg(test)]
#[path = "open_dispatch_tests.rs"]
mod tests;
