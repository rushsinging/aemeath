use super::*;

#[test]
fn builtin_roles_have_distinct_non_empty_styles() {
    let mut seen: Vec<&'static str> = Vec::new();
    for role in BUILTIN_SUB_AGENT_ROLES {
        let text = sub_agent_role_style(role, "en");
        assert!(!text.is_empty(), "role={role} 不得为空");
        assert!(
            !seen.contains(&text),
            "role={role} 的 working_style 不得与其他 role 重复"
        );
        seen.push(text);
    }
}

#[test]
fn unknown_role_falls_back_to_default() {
    assert_eq!(
        sub_agent_role_style("custom-role", "en"),
        SUB_AGENT_ROLE_STYLE_DEFAULT_EN
    );
    assert_eq!(
        sub_agent_role_style("", "zh"),
        SUB_AGENT_ROLE_STYLE_DEFAULT_ZH
    );
    // 未知语言回退英文。
    assert_eq!(
        sub_agent_role_style("coder", "fr"),
        SUB_AGENT_ROLE_STYLE_CODER_EN
    );
}

#[test]
fn styles_are_bilingual_and_differ_per_language() {
    for role in BUILTIN_SUB_AGENT_ROLES {
        assert_ne!(
            sub_agent_role_style(role, "zh"),
            sub_agent_role_style(role, "en"),
            "role={role} 中英不得相同"
        );
    }
}

#[test]
fn writing_roles_forbid_bash_rewrites_and_readonly_roles_do_not_write() {
    for role in ["coder", "tester"] {
        for lang in ["zh", "en"] {
            let text = sub_agent_role_style(role, lang);
            assert!(text.contains("NEVER"), "role={role} lang={lang}");
            assert!(text.contains("sed -i"), "role={role} lang={lang}");
            assert!(text.contains("Edit"), "role={role} lang={lang}");
        }
    }

    for role in ["planner", "explorer", "reviewer"] {
        let text = sub_agent_role_style(role, "en");
        assert!(
            text.contains("do not modify files"),
            "只读 role={role} 必须显式禁止改文件"
        );
        assert!(
            !text.contains("sed -i"),
            "只读 role={role} 不需要 Bash 改写禁令"
        );
    }

    // 通用默认同样禁止 Bash 改写。
    assert!(SUB_AGENT_ROLE_STYLE_DEFAULT_EN.contains("sed -i"));
    assert!(SUB_AGENT_ROLE_STYLE_DEFAULT_ZH.contains("sed -i"));
}

#[test]
fn every_style_caps_files_per_round() {
    for role in BUILTIN_SUB_AGENT_ROLES {
        for lang in ["zh", "en"] {
            let text = sub_agent_role_style(role, lang);
            assert!(
                text.contains("3 files") || text.contains("3 个文件"),
                "role={role} lang={lang} 必须保留每轮读文件上限"
            );
        }
    }
}
