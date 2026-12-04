use super::*;

#[test]
fn sub_agent_static_prompt_substitutes_all_placeholders() {
    let text = sub_agent_static_prompt("en", "/tmp/project", true, 600, "coder", None);
    assert!(text.contains("Working directory: /tmp/project"));
    assert!(text.contains("Is a git repository: true"));
    assert!(text.contains("wall-clock timeout: 600s"));
    assert!(!text.contains("{cwd_str}"));
    assert!(!text.contains("{is_git}"));
    assert!(!text.contains("{timeout_secs}"));
    assert!(!text.contains("{role_style}"));
    // role 段已嵌入，不再是占位符。
    assert!(text.contains("# Role: coder"));
    assert!(text.contains("TaskData*"));
    assert!(text.contains("blocked:"));
    // 不含 main static prompt 的身份句与 agent 名册。
    assert!(!text.contains("You are an interactive software-engineering agent"));
    assert!(!text.contains("Available Agent Roles"));
}

#[test]
fn sub_agent_static_prompt_is_bilingual_and_role_specific() {
    let zh = sub_agent_static_prompt("zh", "/tmp/project", false, 60, "reviewer", None);
    let en = sub_agent_static_prompt("en", "/tmp/project", false, 60, "reviewer", None);
    assert_ne!(zh, en);
    assert!(zh.contains("# 角色：reviewer"));
    assert!(en.contains("# Role: reviewer"));
    assert!(zh.contains("子 agent 契约"));
    // 未知语言回退英文。
    assert_eq!(
        sub_agent_static_prompt("fr", "/tmp/p", false, 60, "coder", None),
        sub_agent_static_prompt("en", "/tmp/p", false, 60, "coder", None)
    );
}

#[test]
fn sub_agent_static_prompt_appends_system_suffix_last() {
    let text = sub_agent_static_prompt(
        "en",
        "/tmp/project",
        false,
        60,
        "coder",
        Some("instance-specific instruction"),
    );
    assert!(text.ends_with("instance-specific instruction"));
    assert!(text.contains("# Role: coder"));
    // 空白 suffix 不追加。
    let blank = sub_agent_static_prompt("en", "/tmp/project", false, 60, "coder", Some("   "));
    assert!(!blank.ends_with("   "));
}

#[test]
fn unknown_role_uses_general_style() {
    let text = sub_agent_static_prompt("en", "/tmp/project", false, 60, "custom-role", None);
    assert!(text.contains("# Role: general"));
}
