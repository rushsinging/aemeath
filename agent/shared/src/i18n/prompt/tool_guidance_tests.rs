use super::*;

#[test]
fn system_tool_guidance_covers_dedicated_tools_in_both_languages() {
    for lang in ["zh", "en"] {
        let text = system_tool_guidance(lang);
        assert!(!text.is_empty(), "lang={lang} 不得为空");
        for tool in ["Read", "Write", "Edit", "Grep", "Glob", "Bash"] {
            assert!(text.contains(tool), "lang={lang} 必须提到专用工具 {tool}");
        }
    }
    assert_ne!(system_tool_guidance("zh"), system_tool_guidance("en"));
    // 未知语言回退英文。
    assert_eq!(system_tool_guidance("fr"), SYSTEM_TOOL_GUIDANCE_EN);
    assert_eq!(system_tool_guidance(""), SYSTEM_TOOL_GUIDANCE_EN);
}

#[test]
fn system_tool_guidance_forbids_bash_editing_in_both_languages() {
    let en = system_tool_guidance("en");
    for pattern in ["sed -i", "heredoc", "tee", "python -c", "perl -i", "awk"] {
        assert!(en.contains(pattern), "英文必须点名 {pattern}");
    }
    assert!(en.contains("NEVER"));

    let zh = system_tool_guidance("zh");
    for pattern in ["sed -i", "heredoc", "tee", "python -c", "perl -i", "awk"] {
        assert!(zh.contains(pattern), "中文必须点名 {pattern}");
    }
    assert!(zh.contains("NEVER"));
    // 例外条款必须存在（格式化器 / patch / 批量重命名）。
    assert!(en.contains("git apply"));
    assert!(zh.contains("git apply"));
    assert!(en.contains("git mv"));
    assert!(zh.contains("git mv"));
}

#[test]
fn background_processes_guidance_is_bilingual_and_falls_back_to_en() {
    let en = background_processes_guidance("en");
    let zh = background_processes_guidance("zh");
    assert_ne!(en, zh);
    assert_eq!(
        background_processes_guidance("fr"),
        BACKGROUND_PROCESSES_GUIDANCE_EN
    );

    for text in [en, zh] {
        assert!(text.contains("BackgroundProcessStatus"));
        assert!(text.contains("BackgroundProcessLogs"));
        assert!(text.contains("BackgroundProcessList"));
        assert!(text.contains("BackgroundProcessWatch"));
        assert!(text.contains("NEVER"));
    }
}
