use super::{Guide, GuideRow, Trigger};

fn row(title: &str, keys: &str, mode: &'static str, trigger: Trigger) -> GuideRow {
    GuideRow {
        keys: keys.into(),
        title: title.into(),
        mode,
        trigger,
    }
}

fn type_text(guide: &mut Guide, text: &str) {
    for ch in text.chars() {
        assert!(guide.input(30, Some(ch)));
    }
}

#[test]
fn every_term_must_match_the_same_shortcut_across_visible_fields() {
    let mut guide = Guide::new(vec![
        row("Straße", "Super+Ö", "Desktop", Trigger::Press),
        row("Straße", "Super+Ö", "Overview", Trigger::Release),
        row("Straße", "Super+O", "Desktop", Trigger::Release),
        row("Straße", "Super+Ö", "Desktop", Trigger::Release),
        row("駅", "Super+Ö", "Desktop", Trigger::Release),
    ]);
    let query = "reLeAse  STRASSE desk +ö";
    type_text(&mut guide, query);
    assert_eq!(guide.query(), query);
    assert_eq!(guide.len(), 1);
    let result = guide.row(0).unwrap();
    assert_eq!(result.title, "Straße");
    assert_eq!(result.keys, "Super+Ö");
    assert_eq!(result.mode, "Desktop");
    assert_eq!(result.trigger, Trigger::Release);
    assert!(guide.row(1).is_none());
}

#[test]
fn edits_reset_selection_and_backspace_recovers_from_no_matches() {
    let mut guide = Guide::new(vec![
        row("Close", "Escape", "Overview", Trigger::Press),
        row("左へ", "Left", "Overview", Trigger::Repeat),
        row("右へ", "Right", "Overview", Trigger::Repeat),
    ]);
    assert!(guide.input(107, None));
    type_text(&mut guide, "repeat");
    assert_eq!(guide.selected(), 0);
    assert_eq!(guide.len(), 2);
    assert!(guide.input(108, None));
    assert_eq!(guide.row(guide.selected()).unwrap().title, "右へ");
    type_text(&mut guide, " 左");
    assert_eq!(guide.selected(), 0);
    assert_eq!(guide.row(0).unwrap().title, "左へ");
    type_text(&mut guide, "右");
    assert_eq!(guide.len(), 0);
    assert!(guide.row(0).is_none());
    for code in [102, 103, 104, 107, 108, 109] {
        assert!(!guide.input(code, None));
    }
    assert_eq!(guide.selected(), 0);
    assert!(guide.input(14, None));
    assert_eq!(guide.query(), "repeat 左");
    assert_eq!(guide.row(0).unwrap().title, "左へ");
    assert!(guide.input(14, None));
    assert!(guide.input(108, None));
    assert!(guide.input(14, None));
    assert_eq!(guide.row(guide.selected()).unwrap().title, "左へ");
}

#[test]
fn navigation_clamps_to_filtered_rows_and_enter_does_not_select_an_action() {
    let mut guide = Guide::new(
        (0..24)
            .map(|i| {
                let mode = if i % 2 == 0 { "Desktop" } else { "Overview" };
                row(&format!("Workspace {i}"), "Enter", mode, Trigger::Press)
            })
            .collect::<Vec<_>>(),
    );
    type_text(&mut guide, "Overview");
    assert!(!guide.input(103, None));
    assert!(guide.input(109, None));
    assert_eq!(guide.row(guide.selected()).unwrap().title, "Workspace 17");
    assert!(guide.input(109, None));
    assert_eq!(guide.row(guide.selected()).unwrap().title, "Workspace 23");
    assert!(!guide.input(108, None));
    assert!(!guide.input(28, Some('\r')));
    assert_eq!(guide.selected(), 11);
    assert!(guide.input(104, None));
    assert_eq!(guide.selected(), 3);
    assert!(guide.input(103, None));
    assert_eq!(guide.selected(), 2);
    assert!(guide.input(104, None));
    assert_eq!(guide.selected(), 0);
    assert!(guide.input(107, None));
    assert_eq!(guide.selected(), 11);
    assert!(guide.input(102, None));
    assert_eq!(guide.selected(), 0);
}

#[test]
fn query_limit_rejects_whole_scalars_and_allows_shorter_replacements() {
    let mut guide = Guide::new(Vec::new());
    assert!(!guide.input(14, None));
    assert!(!guide.input(15, Some('\t')));
    let prefix = "猫".repeat(31);
    type_text(&mut guide, &prefix);
    type_text(&mut guide, "é");
    assert!(!guide.input(30, Some('é')));
    assert!(guide.input(30, Some('x')));
    assert_eq!(guide.query().len(), 96);
    assert!(!guide.input(30, Some('x')));
    assert!(guide.input(14, None));
    assert!(guide.input(14, None));
    assert_eq!(guide.query(), prefix);
    type_text(&mut guide, "犬");
    assert!(guide.query().ends_with('犬'));
}
