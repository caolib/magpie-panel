use super::*;

#[test]
fn an_empty_list_collapses_to_one_row_unless_a_height_was_chosen_by_hand() {
    assert_eq!(list_fit_rows(12, true, false, false), 1);
    assert_eq!(list_fit_rows(12, true, true, false), 12);
    assert_eq!(list_fit_rows(12, false, false, false), 12);
    // The sign-in form keeps its own height.
    assert_eq!(list_fit_rows(12, true, false, true), 12);
    // A zero or negative configured value still asks for one row.
    assert_eq!(list_fit_rows(0, false, false, true), 1);
}

#[test]
fn window_level_menu_commands_select_all_three_modes() {
    for (id, level) in [
        (MENU_NORMAL, WindowLevel::Normal),
        (MENU_TOPMOST, WindowLevel::Topmost),
        (MENU_BOTTOMMOST, WindowLevel::Bottommost),
    ] {
        assert!(is_menu_command(id));
        assert_eq!(menu_window_level(id), Some(level));
    }
    assert_eq!(menu_window_level(MENU_PIN_POSITION), None);
    assert_eq!(menu_window_level(MENU_REFRESH), None);
    assert_eq!(menu_window_level(0), None);
    assert!(!is_menu_command(0));
}
