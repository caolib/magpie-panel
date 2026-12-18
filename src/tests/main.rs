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
fn hand_moves_and_resizes_of_an_empty_list_never_adopt_its_height() {
    // Pure move, even by a pixel of rounding: keep the height and row count.
    assert_eq!(hand_resize(true, false, 67, 67), HandResize::Moved);
    assert_eq!(hand_resize(true, false, 67, 68), HandResize::Moved);
    // Dragging the empty list taller only pauses auto-shrink for this spell.
    assert_eq!(hand_resize(true, false, 67, 200), HandResize::EmptyPause);
    assert_eq!(hand_resize(true, false, 200, 67), HandResize::EmptyPause);
    // With data on screen a hand resize still sets the visible row count.
    assert_eq!(hand_resize(false, false, 602, 400), HandResize::AdoptRows);
    assert_eq!(hand_resize(false, false, 602, 602), HandResize::AdoptRows);
    // The sign-in form keeps its own temporary geometry.
    assert_eq!(hand_resize(true, true, 500, 400), HandResize::AdoptRows);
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
