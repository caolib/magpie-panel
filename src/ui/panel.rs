//! Panel chrome and the table half of the list.
//!
//! The panel has one layout: a table with one row per request. This module
//! draws the header (filter chips, query box, settings button) and owns the
//! hit-test geometry shared by painting and input; `ui::table` draws the rows.

use crate::config::{Account, DisplayField, NameColorTheme};
use crate::model::{Filter, FilterMask, Row};
use crate::theme::{self, Painter};
use crate::ui::layout::{Metrics, Rect};
use crate::ui::table;

/// Colours that mark which connection a row came from.
const ACCOUNT_COLORS: [u32; 4] = [theme::MAUVE, theme::ORANGE, theme::CYAN, 0xFFB0_B8C4];

/// The colour of one connection's tag.
pub(crate) fn account_color(accounts: &[Account], id: &str) -> u32 {
    accounts
        .iter()
        .position(|a| a.id == id)
        .map(|i| ACCOUNT_COLORS[i % ACCOUNT_COLORS.len()])
        .unwrap_or(theme::TEXT_DIM)
}

/// Authored at 96 DPI; multiplied by `Metrics::scale` at draw time.
/// Header filter button: one dropdown replacing the old chip row. Wide enough
/// for the longest label (进行中 / 已完成) plus its caret.
const FILTER_BTN_W: f32 = 62.0;
const FILTER_BTN_H: f32 = 20.0;
/// The settings button, sized for its two-character label.
const SETTINGS_W: f32 = 36.0;
const SETTINGS_H: f32 = 20.0;
/// Header query box, sitting just left of the settings button.
const QUERY_BOX_W: f32 = 92.0;
const QUERY_BOX_H: f32 = 20.0;
/// Gap between the caller name and the status text in the header.
const NAME_GAP: f32 = 8.0;

/// Logical width the header needs so its controls never overlap. The window
/// also refuses to shrink below it, which keeps the auto-fit from leaving a
/// blank strip right of the table.
pub const MIN_LOGICAL_WIDTH: f32 =
    2.0 + FILTER_BTN_W + 8.0 + QUERY_BOX_W + 6.0 + SETTINGS_W + crate::ui::layout::PAD * 2.0;

/// Filter order in the header dropdown menu, top to bottom.
pub(crate) const FILTERS: [Filter; 5] = [
    Filter::All,
    Filter::Completed,
    Filter::Failed,
    Filter::Live,
    Filter::Retried,
];

/// Colour palette for provider and model names.
const NAME_PALETTE: [u32; 9] = [
    theme::CYAN,
    theme::ORANGE,
    0xFFFF_6BC4,
    0xFF4F_E0C0,
    0xFFB9_8CFF,
    0xFFFF_B454,
    0xFF8D_E85B,
    0xFFE0_6BFF,
    0xFFFF_6B6B,
];

/// Alternate name palettes validated against the panel and hover surfaces.
/// Each keeps the upstream scheme's accents while dropping its dimmest tints.
const NORD_PALETTE: [u32; 8] = [
    0xFF88_C0D0, // nord8 frost
    0xFFD0_8770, // nord12 aurora orange
    0xFFEB_CB8B, // nord13 aurora yellow
    0xFFA3_BE8C, // nord14 aurora green
    0xFF81_A1C1, // nord9 frost blue
    0xFFB4_8EAD, // nord15 aurora purple
    0xFF8F_BCBB, // nord7 frost teal
    0xFFBF_616A, // nord11 aurora red
];
const ONE_DARK_PALETTE: [u32; 8] = [
    0xFF61_AFEF, // blue
    0xFF98_C379, // green
    0xFFE5_C07B, // yellow
    0xFFC6_78DD, // purple
    0xFF56_B6C2, // cyan
    0xFFE0_6C75, // red
    0xFFD1_9A66, // orange
    0xFFAB_B2BF, // foreground
];
const DRACULA_PALETTE: [u32; 8] = [
    0xFFFF_79C6, // pink
    0xFFBD_93F9, // purple
    0xFF8B_E9FD, // cyan
    0xFF50_FA7B, // green
    0xFFFF_B86C, // orange
    0xFFF1_FA8C, // yellow
    0xFFFF_5555, // red
    0xFFFF_9580, // soft red
];

fn name_palette(theme: NameColorTheme) -> &'static [u32] {
    match theme {
        NameColorTheme::Classic => &NAME_PALETTE,
        NameColorTheme::Nord => &NORD_PALETTE,
        NameColorTheme::OneDark => &ONE_DARK_PALETTE,
        NameColorTheme::Dracula => &DRACULA_PALETTE,
    }
}

/// Hand colours out in bottom-to-top encounter order; overflow keeps neutral ink.
fn rank_palette<T>(names: &mut [(T, u32)], theme: NameColorTheme) {
    let palette = name_palette(theme);
    for (i, (_, color)) in names.iter_mut().enumerate() {
        *color = palette.get(i).copied().unwrap_or(theme::TEXT);
    }
}

/// Map each distinct provider to a colour, scanning the displayed rows bottom-up.
pub(crate) fn provider_palette(rows: &[Row], theme: NameColorTheme) -> Vec<(&str, u32)> {
    let mut map: Vec<(&str, u32)> = Vec::new();
    for row in rows.iter().rev() {
        if let Some(provider) = row.provider.as_deref()
            && !map.iter().any(|(n, _)| *n == provider)
        {
            map.push((provider, 0));
        }
    }
    rank_palette(&mut map, theme);
    map
}

pub(crate) type ModelColorKey<'a> = (&'a str, Option<&'a str>, Option<&'a str>);

/// Effort is part of the model's identity; routing brackets are not. When two
/// sessions share a model and provider, the session joins the key so the
/// model cell can wear a different colour per conversation.
pub(crate) fn model_color_key(row: &Row) -> ModelColorKey<'_> {
    let (model, effort) = row.model_key();
    let session = row
        .session_shared
        .then_some(row.session.as_deref())
        .flatten();
    (model, effort, session)
}

/// Map model/effort pairs to colours, scanning displayed rows bottom-up.
pub(crate) fn model_palette(rows: &[Row], theme: NameColorTheme) -> Vec<(ModelColorKey<'_>, u32)> {
    let mut map = Vec::new();
    for row in rows.iter().rev() {
        let key = model_color_key(row);
        if !map.iter().any(|(n, _)| *n == key) {
            map.push((key, 0));
        }
    }
    rank_palette(&mut map, theme);
    map
}

/// Everything the list needs besides the rows themselves.
pub struct ListView<'a> {
    pub rows: &'a [Row],
    /// Unix seconds, used to render relative ages.
    pub now: i64,
    pub scroll: f32,
    pub hover: Option<usize>,
    pub selected: Option<usize>,
    pub status_text: Option<(String, bool)>,
    /// Saved connections; more than one means every row is tagged with its own.
    pub accounts: &'a [Account],
    /// A connection did not answer the last poll: the settings button turns red.
    pub settings_alert: bool,
    pub pinned: bool,
    /// Selected status-filter bits; the header dropdown summarises this.
    pub filter: FilterMask,
    /// Table columns the user switched off.
    pub hidden_fields: &'a [DisplayField],
    /// Show the switched-off upstream-model column for one look, until the
    /// panel loses attention again.
    pub peek_upstream: bool,
    /// All configurable columns in saved order, including hidden ones.
    pub field_order: Vec<DisplayField>,
    /// Palette for model and provider names; other cell colours stay fixed.
    pub name_color_theme: NameColorTheme,
    /// The text the list was narrowed to, if the header box was submitted.
    pub query: Option<&'a str>,
    /// What is typed into the header box.
    pub query_draft: &'a str,
    /// The header box holds the keyboard, so it draws a caret.
    pub query_editing: bool,
    pub query_caret: bool,
}

impl ListView<'_> {
    /// Whether one column should be drawn.
    pub fn shows(&self, field: DisplayField) -> bool {
        !self.hidden_fields.contains(&field)
            || (field == DisplayField::UpstreamModel && self.peek_upstream)
    }

    /// Whether the upstream-model column is switched off in the settings.
    fn upstream_hidden(&self) -> bool {
        self.hidden_fields.contains(&DisplayField::UpstreamModel)
    }

    /// Whether a row's yellow mismatch dot is the only clue to the reply
    /// model, i.e. clicking it should reveal the hidden upstream column.
    pub fn peeks_upstream(&self, row: &Row) -> bool {
        row.model_mismatch && self.upstream_hidden()
    }

    /// The caller a row names for the "one caller" check: the displayed name
    /// when it still has text, otherwise the raw id. An abbreviation that
    /// deletes the text (a row that shows only an icon) still counts as a caller.
    fn agent_key(row: &Row) -> Option<&str> {
        row.agent
            .as_deref()
            .map(str::trim)
            .filter(|agent| !agent.is_empty())
            .or_else(|| {
                row.agent_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|agent| !agent.is_empty())
            })
    }

    /// The representative row when every displayed row names the same caller
    /// and the agent column can step aside. One row without a caller (a live
    /// request, an old record) keeps the column: a partly empty list must not
    /// read as "only this caller".
    pub fn single_agent_row(&self) -> Option<&Row> {
        if !self.shows(DisplayField::Agent) {
            return None;
        }
        let mut found: Option<&Row> = None;
        for row in self.rows {
            let key = Self::agent_key(row)?;
            match found {
                Some(first) if Self::agent_key(first) != Some(key) => return None,
                Some(_) => {}
                None => found = Some(row),
            }
        }
        found
    }
}

/// Draw one frame. Returns the client width the table wants when that differs
/// from the one the window has, so the caller can resize.
pub fn draw(
    p: &Painter,
    fonts: &theme::Fonts,
    m: Metrics,
    v: &ListView,
    logos: &crate::ui::logo::LogoCache,
) -> Option<f32> {
    p.fill_rect(0.0, 0.0, m.width, m.height, theme::BG);
    draw_header(p, fonts, m, v, logos);
    let wanted = table::draw(p, fonts, m, v, logos).map(|w| w.max(header_min_width(m)));
    draw_edge(p, m);
    wanted
}

/// Split the header's free width between the caller name and the status text.
/// The status keeps the width it needs; the name takes what is left of it and
/// is ellipsized past that. Returns `(name_w, status_w)`.
fn header_slots(total: f32, status_w: f32, gap: f32) -> (f32, f32) {
    let total = total.max(0.0);
    if status_w <= 0.0 {
        return (total, 0.0);
    }
    let status = status_w.min(total);
    ((total - status - gap).max(0.0), status)
}

/// Width the header's controls need so nothing overlaps.
pub fn header_min_width(m: Metrics) -> f32 {
    MIN_LOGICAL_WIDTH * m.scale
}

/// One-pixel outline so the panel separates from whatever is behind it.
fn draw_edge(p: &Painter, m: Metrics) {
    let c = theme::with_alpha(theme::BORDER, 0xE0);
    let t = m.scale.max(1.0);
    p.fill_rect(0.0, 0.0, m.width, t, c);
    p.fill_rect(0.0, m.height - t, m.width, t, c);
    p.fill_rect(0.0, 0.0, t, m.height, c);
    p.fill_rect(m.width - t, 0.0, t, m.height, c);
}

pub fn settings_button(m: Metrics) -> Rect {
    Rect {
        x: m.width - m.pad() - SETTINGS_W * m.scale,
        y: (m.header_h - SETTINGS_H * m.scale) / 2.0,
        w: SETTINGS_W * m.scale,
        h: SETTINGS_H * m.scale,
    }
}

/// The tail of `text` that fits in `width`.
fn fitting_tail<'a>(p: &Painter, font: &theme::DualFont, text: &'a str, width: f32) -> &'a str {
    if p.dual_measure(font, text) <= width {
        return text;
    }
    let mut start = 0;
    for (i, _) in text.char_indices() {
        if p.dual_measure(font, &text[i..]) <= width {
            start = i;
            break;
        }
        start = i;
    }
    &text[start..]
}

/// The header's query box, immediately left of the settings button.
pub fn query_box_rect(m: Metrics) -> Rect {
    let settings = settings_button(m);
    let s = m.scale;
    Rect {
        x: settings.x - 6.0 * s - QUERY_BOX_W * s,
        y: (m.header_h - QUERY_BOX_H * s) / 2.0,
        w: QUERY_BOX_W * s,
        h: QUERY_BOX_H * s,
    }
}

fn draw_header(
    p: &Painter,
    fonts: &theme::Fonts,
    m: Metrics,
    v: &ListView,
    logos: &crate::ui::logo::LogoCache,
) {
    let s = m.scale;
    let y = 6.0 * s;

    let settings = settings_button(m);
    let (settings_fill, settings_text) = if v.settings_alert {
        (theme::with_alpha(theme::RED, 0x38), theme::RED)
    } else {
        (theme::CARD_HOVER, theme::TEXT_DIM)
    };
    p.round_rect(
        settings.x,
        settings.y,
        settings.w,
        settings.h,
        3.0 * s,
        settings_fill,
        true,
    );
    p.dual_text(
        &fonts.small,
        "设置",
        settings.x,
        settings.y,
        settings.w,
        settings.h,
        settings_text,
        theme::ALIGN_CENTER,
    );

    let box_ = query_box_rect(m);
    p.round_rect(
        box_.x,
        box_.y,
        box_.w,
        box_.h,
        3.0 * s,
        theme::INPUT_BG,
        true,
    );
    p.round_rect(
        box_.x,
        box_.y,
        box_.w,
        box_.h,
        3.0 * s,
        theme::INPUT_BORDER,
        false,
    );
    let pad = 5.0 * s;
    let inner_w = (box_.w - pad * 2.0).max(0.0);
    let placeholder = v.query_draft.is_empty() && !v.query_editing;
    let visible = if placeholder {
        "搜索…"
    } else {
        fitting_tail(p, &fonts.small, v.query_draft, inner_w)
    };
    p.dual_text(
        &fonts.small,
        visible,
        box_.x + pad,
        box_.y,
        inner_w,
        box_.h,
        if placeholder {
            theme::TEXT_FAINT
        } else {
            theme::TEXT
        },
        theme::ALIGN_NEAR,
    );
    if v.query_editing && v.query_caret {
        let tw = p.dual_measure(&fonts.small, visible).min(inner_w);
        let cx = box_.x + pad + tw;
        p.fill_rect(
            cx,
            box_.y + 4.0 * s,
            s.max(1.0),
            box_.h - 8.0 * s,
            theme::TEXT,
        );
    }

    // Lock icon when window position is pinned.
    if v.pinned {
        let lx = m.pad() + 2.0;
        let ly = y + 4.0 * s;
        let c = theme::TEXT_DIM;
        let bw = 7.0 * s;
        p.round_rect(lx + 1.5 * s, ly, 4.0 * s, 5.0 * s, 2.0 * s, c, false);
        p.round_rect(lx, ly + 3.0 * s, bw, 5.0 * s, 1.5 * s, c, true);
    }

    let btn = filter_button(m, v);
    p.round_rect(btn.x, btn.y, btn.w, btn.h, 3.0 * s, theme::CARD_HOVER, true);
    let (label, color) = filter_summary(v.filter);
    let caret_w = 7.0 * s;
    let text_w = (btn.w - 10.0 * s - caret_w).max(0.0);
    p.dual_text(
        &fonts.small,
        &label,
        btn.x + 5.0 * s,
        btn.y + (btn.h - 14.0 * s) / 2.0,
        text_w,
        14.0 * s,
        color,
        theme::ALIGN_NEAR,
    );
    // A small downward caret marks the button as a dropdown.
    let cx = btn.x + btn.w - 5.0 * s - 3.0 * s;
    let cy = btn.y + btn.h / 2.0 - 1.0 * s;
    p.fill_rect(cx, cy, 5.0 * s, 1.0 * s, theme::TEXT_DIM);
    p.fill_rect(
        cx + 1.0 * s,
        cy + 1.0 * s,
        3.0 * s,
        1.0 * s,
        theme::TEXT_DIM,
    );
    p.fill_rect(
        cx + 2.0 * s,
        cy + 2.0 * s,
        1.0 * s,
        1.0 * s,
        theme::TEXT_DIM,
    );

    let x = btn.x + btn.w + 8.0 * s;

    let sub_right = box_.x - 8.0 * s;
    let free = (sub_right - x).max(0.0);
    let (text, color) = match &v.status_text {
        Some((message, true)) => (message.clone(), theme::RED),
        Some((message, false)) => (message.clone(), theme::GREEN),
        None => (String::new(), theme::TEXT_FAINT),
    };
    let status_w = if text.is_empty() {
        0.0
    } else {
        p.dual_measure(&fonts.small, &text)
    };
    let (name_w, status_w) = header_slots(free, status_w, NAME_GAP * s);
    let mut next = x;
    if name_w > 0.0
        && let Some(agent_row) = v.single_agent_row()
    {
        let mut tx = x;
        let mut tw = name_w;
        // A caller that wears an icon keeps it here, even when its name was
        // shortened to nothing and only the mark remains.
        if let Some(logo) = agent_row.agent_logo.as_ref() {
            let side = (theme::ICON_SIZE * s).round();
            let top = (y + (18.0 * s - side) / 2.0).round();
            if let Some(fill) = logo.bg {
                p.round_rect(
                    tx.round(),
                    top,
                    side,
                    side,
                    (theme::ICON_RADIUS * s).round(),
                    fill,
                    true,
                );
            }
            if let Some(image) = logos.get(&logo.source) {
                let inset = if logo.bg.is_some() {
                    (theme::ICON_INSET * s).round()
                } else {
                    0.0
                };
                p.draw_image_fit(
                    image,
                    tx.round() + inset,
                    top + inset,
                    side - inset * 2.0,
                    side - inset * 2.0,
                );
            }
            let adv = (theme::ICON_SIZE + theme::ICON_GAP) * s;
            tx += adv;
            tw = (tw - adv).max(0.0);
        }
        if tw > 0.0 {
            let label = agent_row.agent.as_deref().unwrap_or("");
            let shown = table::ellipsize(label, tw, |text| p.dual_measure(&fonts.small, text));
            p.dual_text(
                &fonts.small,
                &shown,
                tx,
                y,
                tw,
                18.0 * s,
                theme::TEXT_FAINT,
                theme::ALIGN_NEAR,
            );
        }
        next = x + name_w + NAME_GAP * s;
    }
    if status_w > 0.0 {
        p.dual_text(
            &fonts.small,
            &text,
            next,
            y,
            status_w,
            18.0 * s,
            color,
            theme::ALIGN_NEAR,
        );
    }

    p.fill_rect(0.0, m.header_h - 1.0, m.width, 1.0, theme::SEPARATOR);
}

/// The placeholder for a list with nothing to show.
pub(crate) fn draw_empty(p: &Painter, fonts: &theme::Fonts, m: Metrics, v: &ListView) {
    let label = if v.query.is_some() {
        "未找到匹配记录"
    } else {
        "等待数据…"
    };
    p.dual_text(
        &fonts.body,
        label,
        0.0,
        m.rows_top() + m.rows_viewport_h() / 2.0 - 10.0 * m.scale,
        m.width,
        20.0 * m.scale,
        theme::TEXT_FAINT,
        theme::ALIGN_CENTER,
    );
}

/// The header's filter dropdown button, laid out exactly as `draw_header`
/// draws it. Pinned mode is display-only but keeps the same geometry.
pub fn filter_button(m: Metrics, v: &ListView) -> Rect {
    let s = m.scale;
    let x = if v.pinned {
        m.pad() + 2.0 + 7.0 * s + 6.0 * s
    } else {
        m.pad() + 2.0
    };
    Rect {
        x,
        y: (m.header_h - FILTER_BTN_H * s) / 2.0,
        w: FILTER_BTN_W * s,
        h: FILTER_BTN_H * s,
    }
}

/// The button label and colour for a filter mask: 全部, one status, or a count.
fn filter_summary(mask: FilterMask) -> (String, u32) {
    let mut active = FILTERS.iter().filter(|f| mask & f.mask() != 0);
    let (Some(first), None) = (active.next(), active.next()) else {
        let count = FILTERS.iter().filter(|f| mask & f.mask() != 0).count();
        return if count == 0 {
            ("全部".into(), theme::WHITE)
        } else {
            (format!("{count}项"), theme::TEXT)
        };
    };
    let color = match first {
        Filter::All => theme::WHITE,
        Filter::Completed => theme::GREEN,
        Filter::Failed => theme::RED,
        Filter::Live => theme::BLUE,
        Filter::Retried => theme::YELLOW,
    };
    (first.label().into(), color)
}

/// Hit-test a point in viewport space.
pub fn hit_row(m: Metrics, v: &ListView, x: f32, y: f32) -> Option<usize> {
    if x < m.pad() || x > m.width - m.pad() {
        return None;
    }
    m.row_at(y, v.scroll, v.rows.len())
}

/// The row a point is over that takes a click, if any. Only rows with
/// something to explain — a failure or retry, or a yellow mismatch dot whose
/// upstream-model column is hidden — take a click; everything else stays a
/// drag handle.
pub fn hit_action_row(m: Metrics, v: &ListView, x: f32, y: f32) -> Option<usize> {
    if v.pinned {
        return None;
    }
    let index = hit_row(m, v, x, y)?;
    v.rows
        .get(index)
        .filter(|row| row.is_error() || v.peeks_upstream(row))
        .map(|_| index)
}

#[cfg(test)]
#[path = "../tests/ui/panel.rs"]
mod tests;
