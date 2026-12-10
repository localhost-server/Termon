use termon_core::config::{
    default_config_path, load_config, save_config, Config, KeymapPreset, SmartResumeRule,
    StartupMode,
};
use termon_core::layout::{
    active_pane_ids, reinsert_pane, remove_pane, resize_split, split_pane, LayoutNode,
    PaneInsertion, SplitDirection,
};

#[test]
fn config_defaults_match_spec_and_roundtrip_toml() {
    let cfg = Config::default();
    assert_eq!(cfg.keymap_preset, KeymapPreset::Browser);
    assert_eq!(cfg.undo_grace_secs, 20);
    assert_eq!(cfg.retention_days, 90);
    assert_eq!(cfg.output_capture_cap_bytes, 65_536);
    assert_eq!(cfg.startup_mode, StartupMode::FreshTab);
    assert!(!cfg.alt_screen_passthrough);
    assert!(cfg.shell_integration);
    assert_eq!(cfg.theme.preset, "termon");
    assert_eq!(cfg.theme.font_size, 14);
    assert_eq!(cfg.theme.ui_transparency_pct, 0);
    assert_eq!(cfg.theme.window_opacity_pct, 100);
    assert!(!cfg.theme.sync_text_to_border);
    let tmp = std::env::temp_dir().join(format!("termon-cfg-{}.toml", uuid::Uuid::new_v4()));
    save_config(&tmp, &cfg).unwrap();
    let loaded = load_config(&tmp).unwrap();
    assert_eq!(loaded, cfg);
    let _ = std::fs::remove_file(tmp);
}

#[test]
fn layout_split_close_resize_and_reinsert_fallback() {
    let root = LayoutNode::leaf("p1");
    let after_v = split_pane(&root, "p1", "p2", SplitDirection::Vertical, 0.5).unwrap();
    let after_h = split_pane(&after_v, "p2", "p3", SplitDirection::Horizontal, 0.4).unwrap();
    assert_eq!(active_pane_ids(&after_h), vec!["p1", "p2", "p3"]);

    let resized = resize_split(&after_h, "p1", "p2", 0.65).unwrap();
    let without_p2 = remove_pane(&resized, "p2").unwrap().unwrap();
    assert_eq!(active_pane_ids(&without_p2), vec!["p1", "p3"]);

    // Parent p1 still exists -> reinserts next to p1
    let restored = reinsert_pane(
        &without_p2,
        "p2",
        Some("p1"),
        "p3",
        SplitDirection::Vertical,
        0.5,
    );
    assert_eq!(active_pane_ids(&restored), vec!["p1", "p2", "p3"]);

    // Parent missing -> falls back cleanly to splitting focused pane p3 (Review Focus #5)
    let fallback = reinsert_pane(
        &without_p2,
        "p4",
        Some("gone"),
        "p3",
        SplitDirection::Horizontal,
        0.5,
    );
    assert_eq!(active_pane_ids(&fallback), vec!["p1", "p3", "p4"]);
}

#[test]
fn config_partial_and_forward_compatible_toml_and_defaults() {
    let defaults = Config::default();
    assert!(defaults
        .smart_resume_rules
        .contains(&SmartResumeRule::new("claude", "claude --continue")));
    assert!(defaults
        .smart_resume_rules
        .contains(&SmartResumeRule::new("agy", "agy")));
    assert!(!defaults.shell.is_empty());

    let cfg_path = default_config_path();
    assert!(cfg_path.ends_with(std::path::Path::new("termon").join("config.toml")));

    let tmp = std::env::temp_dir().join(format!("termon-partial-{}.toml", uuid::Uuid::new_v4()));
    std::fs::write(
        &tmp,
        r#"
undo_grace_secs = 45
future_unknown_key = "ignored"
"#,
    )
    .unwrap();
    let loaded = load_config(&tmp).unwrap();
    assert_eq!(loaded.undo_grace_secs, 45);
    assert_eq!(loaded.retention_days, 90);
    assert_eq!(loaded.keymap_preset, KeymapPreset::Browser);
    let _ = std::fs::remove_file(tmp);
}

#[test]
fn layout_clamps_ratio_handles_last_pane_and_json_roundtrip() {
    let root = LayoutNode::leaf("p1");
    assert_eq!(remove_pane(&root, "p1").unwrap(), None);
    assert!(remove_pane(&root, "missing").is_err());

    let split = split_pane(&root, "p1", "p2", SplitDirection::Vertical, 0.01).unwrap();
    match &split {
        LayoutNode::Split { ratio, .. } => assert!((*ratio - 0.1).abs() < f32::EPSILON),
        _ => panic!("expected split"),
    }

    let resized = resize_split(&split, "p1", "p2", 0.99).unwrap();
    match &resized {
        LayoutNode::Split { ratio, .. } => assert!((*ratio - 0.9).abs() < f32::EPSILON),
        _ => panic!("expected split"),
    }

    assert!(resize_split(&split, "p2", "p1", 0.5).is_err());

    let json = serde_json::to_string(&resized).unwrap();
    let decoded: LayoutNode = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, resized);

    let insertion = PaneInsertion {
        pane_id: "p3".to_string(),
        parent_pane_id: Some("p1".to_string()),
        direction: SplitDirection::Horizontal,
        ratio: 0.3,
    };
    let with_p3 = insertion.apply(&resized, "p2");
    assert_eq!(active_pane_ids(&with_p3), vec!["p1", "p3", "p2"]);
}
