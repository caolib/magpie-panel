//! Table layout: one row per request, one column per visible cell.
//!
//! Columns fit their widest text, except the supplier cell, which has a
//! density-scaled cap and ellipsis for long account names. The table reports
//! the width it needs so the caller can fit the window.

use windows::Win32::Graphics::GdiPlus::RectF;

use crate::config::DisplayField;
use crate::format as fmt;
use crate::model::{self, Protocol, Row};
use crate::theme::{self, Painter};
use crate::ui::layout::Metrics;
use crate::ui::logo::LogoCache;
use crate::ui::panel::{self, ListView};

/// Horizontal padding inside a cell, on each side.
const CELL_HPAD: f32 = 1.0;

/// Headroom added to the rectangle a cell is drawn in: GDI+ trims text the
/// moment the layout rectangle is narrower than the measured text.
const CELL_SLACK: f32 = 0.5;

/// The space a cell's text may occupy: the column width minus padding, plus
/// the draw slack. Without the slack, adding and removing the padding in f32
/// can leave the budget a fraction of a pixel under the width the column was
/// measured from, so a label that fits exactly ellipsizes itself.
fn cell_text_width(width: f32, scale: f32) -> f32 {
    (width - CELL_HPAD * scale * 2.0 + CELL_SLACK * scale).max(0.0)
}

/// Full supplier column width at base density, including horizontal padding.
const PROVIDER_MAX_WIDTH: f32 = 180.0;
/// The cache column shows percentages normally; an error type can be long, so
/// it takes the same cap as the supplier cell.
const CACHE_MAX_WIDTH: f32 = PROVIDER_MAX_WIDTH;

/// The status cell is a dot, not a word.
const STATUS_DOT: &str = "●";

/// The stream cell is one character too: 「流」when the reply was streamed,
/// 「非」when a successful row carries no first-token timing (so it certainly
/// was not), and blank when the record cannot tell (a failed or live row).
const STREAM_MARK: &str = "流";

/// Marks a successful reply that was certainly not streamed.
const STREAM_PLAIN_MARK: &str = "非";

/// Replaces the status dot when Magpie recorded the call as the agent
/// compacting its context (`kind == "compact"`).
const COMPACT_SHAPE: &str = "▲";

/// Latency thresholds in milliseconds: past a minute the whole cell turns
/// yellow, past two minutes red.
const LATENCY_SLOW_MS: i64 = 60_000;
const LATENCY_CRITICAL_MS: i64 = 120_000;

/// Readings above this are treated as noise (tiny local models, skewed
/// timings) and left blank rather than shown as a plausible number.
const SPEED_MAX_TPS: f64 = 999.0;

/// Readings past this are suspect; they stay visible but fade into the
/// background so they do not read like a normal measurement.
const SPEED_FAINT_TPS: f64 = 300.0;

/// One table column: the status dot, followed by one column per visible cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Status,
    Field(DisplayField),
}

impl Column {
    /// Every column of the table, in draw order. Columns with nothing to show
    /// in the current rows are dropped.
    fn all(v: &ListView) -> Vec<Column> {
        let mut out = vec![Column::Status];
        for &field in &v.field_order {
            if !v.shows(field) {
                continue;
            }
            let keep = match field {
                // One caller for every row: the header carries the name
                // instead, and the column stops taking width.
                DisplayField::Agent => v.single_agent_row().is_none(),
                DisplayField::Retry => v.rows.iter().any(has_retry),
                // The cache cell already carries the status code of a failed
                // request, so the error column only earns its width when the
                // cache column is switched off.
                DisplayField::Error => {
                    !v.shows(DisplayField::Cache)
                        && v.rows.iter().any(|row| error_code(row).is_some())
                }
                DisplayField::Stream => v.rows.iter().any(|row| row.stream.is_some()),
                DisplayField::UpstreamModel => v.rows.iter().any(|row| row.served_model.is_some()),
                _ => true,
            };
            if keep {
                out.push(Column::Field(field));
            }
        }
        out
    }

    /// The cell's value, or `None` when the row has none for this column.
    fn value(self, row: &Row, now: i64) -> Option<String> {
        match self {
            Column::Status => Some(
                if row.is_compaction() {
                    COMPACT_SHAPE
                } else {
                    STATUS_DOT
                }
                .into(),
            ),
            Column::Field(field) => match field {
                DisplayField::Stream => row.stream.map(|streamed| {
                    if streamed {
                        STREAM_MARK
                    } else {
                        STREAM_PLAIN_MARK
                    }
                    .to_string()
                }),
                DisplayField::Model => Some(row.display_model()),
                DisplayField::UpstreamModel => row.served_model.clone(),
                DisplayField::Protocol => protocol_text(row),
                DisplayField::Agent => text(row.agent.as_deref()),
                DisplayField::Provider => row.provider_label(),
                // Only reachable through an old config; the key now rides in
                // the provider cell.
                DisplayField::ProviderKey => {
                    text(row.borrowed_key.as_deref().or(row.provider_key.as_deref()))
                }
                DisplayField::Tokens => {
                    (row.total_tokens() > 0).then(|| fmt::tokens_compact(row.total_tokens()))
                }
                // Errors stay compact even if the failed attempt used cache.
                DisplayField::Cache if error_code(row).is_some() => cache_error_text(row),
                DisplayField::Cache => row
                    .cache_hit_hundredths()
                    .map(|(whole, frac)| format!("{whole}.{frac:02}%")),
                DisplayField::CacheWrite => (row.write_cached_tokens > 0)
                    .then(|| format!("写 {}", fmt::tokens_compact(row.write_cached_tokens))),
                DisplayField::Speed => speed_text(row),
                DisplayField::Retry => retry_text(row),
                DisplayField::Cost => row.total_cost.map(fmt::cost),
                DisplayField::FirstToken => fmt::first_token(row.latency_ms, row.first_token_ms),
                DisplayField::TotalTime => fmt::total_latency(row.latency_ms, row.first_token_ms),
                // Legacy merged column: never part of the table.
                DisplayField::Latency => None,
                DisplayField::Completion => completion_text(row),
                DisplayField::Source => source_text(row),
                DisplayField::Error => error_code(row),
                DisplayField::Account => text(Some(&row.account_name)),
                DisplayField::CreatedAt => match row.started_at.as_deref() {
                    Some(iso) if crate::time::parse_unix(iso).is_some() => {
                        Some(fmt::relative_time(Some(iso), now))
                    }
                    _ => None,
                },
            },
        }
    }

    fn text(self, row: &Row, now: i64) -> String {
        self.value(row, now).unwrap_or_default()
    }

    /// The colour the cell is drawn with. A cell with no value keeps the row's
    /// status colour, so a missing reading still reads as "not yet".
    fn color(
        self,
        row: &Row,
        v: &ListView,
        providers: &[(&str, u32)],
        models: &[(panel::ModelColorKey<'_>, u32)],
    ) -> u32 {
        if self.value(row, v.now).is_none() {
            return theme::status_color(row.status);
        }
        match self {
            // The mismatch warning outranks the failure colour, so a failed
            // request that also got a different model back still shows yellow.
            Column::Status if row.model_mismatch => theme::YELLOW,
            Column::Status => theme::status_color(row.status),
            Column::Field(field) => match field {
                DisplayField::Stream if row.stream == Some(true) => model_color(row, models),
                DisplayField::Stream => theme::TEXT_DIM,
                DisplayField::Model => model_color(row, models),
                DisplayField::UpstreamModel | DisplayField::Protocol => theme::TEXT_DIM,
                DisplayField::Agent => theme::TEXT_FAINT,
                DisplayField::Provider => providers
                    .iter()
                    .find(|(name, _)| Some(*name) == row.provider.as_deref())
                    .map(|(_, color)| *color)
                    .unwrap_or(theme::CYAN),
                DisplayField::ProviderKey => theme::TEXT_FAINT,
                DisplayField::Tokens => theme::TEXT_DIM,
                DisplayField::Cache if is_cancelled(row) => theme::TEXT_FAINT,
                DisplayField::Cache if error_code(row).is_some() => theme::RED,
                DisplayField::Cache => match row.cache_hit_rate() {
                    Some(_) if row.cache_hit_is_low() => theme::RED,
                    Some(_) => theme::GREEN,
                    None => theme::RED,
                },
                DisplayField::CacheWrite => theme::TEXT_DIM,
                DisplayField::Speed => match row.tps() {
                    Some(tps) if tps > SPEED_FAINT_TPS => theme::TEXT_FAINT,
                    _ => theme::TEXT_DIM,
                },
                DisplayField::Retry => theme::RED,
                DisplayField::Cost => theme::YELLOW,
                DisplayField::FirstToken => latency_color(row.first_token_ms),
                DisplayField::TotalTime => latency_color(row.latency_ms),
                DisplayField::Latency => theme::TEXT_DIM,
                DisplayField::Completion => theme::TEXT_DIM,
                DisplayField::Source => theme::TEXT_FAINT,
                DisplayField::Error if is_cancelled(row) => theme::TEXT_FAINT,
                DisplayField::Error => theme::RED,
                DisplayField::Account => panel::account_color(v.accounts, &row.account_id),
                DisplayField::CreatedAt => theme::TEXT_FAINT,
            },
        }
    }
}

/// The icon a column's cell wears, from the row's pre-resolved mappings.
fn cell_logo<'a>(
    row: &'a Row,
    column: &Column,
) -> Option<&'a std::sync::Arc<crate::config::ModelLogo>> {
    match column {
        Column::Field(DisplayField::Model) => row.logo.as_ref(),
        Column::Field(DisplayField::Provider) => row.provider_logo.as_ref(),
        Column::Field(DisplayField::Agent) => row.agent_logo.as_ref(),
        _ => None,
    }
}

/// The model cell's colour, shared by the stream mark so a highlighted row
/// keeps one name colour: the alert red wins, then the per-model palette.
fn model_color(row: &Row, models: &[(panel::ModelColorKey<'_>, u32)]) -> u32 {
    if row.fable_input_high {
        return theme::RED;
    }
    models
        .iter()
        .find(|(key, _)| *key == panel::model_color_key(row))
        .map(|(_, color)| *color)
        .unwrap_or(theme::TEXT)
}

/// Each latency half is judged by its own reading: the first-token wait and
/// the total wait each cross the slow/critical thresholds separately.
fn latency_color(ms: Option<i64>) -> u32 {
    let ms = ms.unwrap_or(0);
    if ms >= LATENCY_CRITICAL_MS {
        theme::RED
    } else if ms >= LATENCY_SLOW_MS {
        theme::YELLOW
    } else {
        theme::TEXT_DIM
    }
}

fn has_retry(row: &Row) -> bool {
    row.tries > 1 || row.handed_on
}

fn retry_text(row: &Row) -> Option<String> {
    // Merged request rows carry the whole attempt count; an unmerged
    // handed-on attempt only knows it was not the final result.
    if row.tries > 1 {
        return Some(format!("{}×", row.tries - 1));
    }
    row.handed_on.then(|| "换".into())
}

/// ` 50 tps`. Right-padded to three digits so the column stays aligned as
/// readings change width. Readings past `SPEED_MAX_TPS` are dropped: they come
/// from sub-second generations where the timing, not the model, dominates.
fn speed_text(row: &Row) -> Option<String> {
    row.tps()
        .filter(|tps| *tps <= SPEED_MAX_TPS)
        .map(|tps| format!("{tps:>3.0} tps"))
}

fn text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// `mess → chat`, or a single protocol name.
fn protocol_text(row: &Row) -> Option<String> {
    match row.protocol() {
        Protocol::Same(name) | Protocol::Single(name) => Some(name),
        Protocol::Converted { from, to } => Some(format!("{from} → {to}")),
        Protocol::Unknown => None,
    }
}

/// `出 1.2k 思 340`: completion tokens, with the reasoning share called out.
fn completion_text(row: &Row) -> Option<String> {
    if row.completion_tokens <= 0 {
        return None;
    }
    let mut label = format!("出 {}", fmt::tokens_compact(row.completion_tokens));
    if row.reasoning_tokens > 0 {
        label.push_str(&format!(
            " 思 {}",
            fmt::tokens_compact(row.reasoning_tokens)
        ));
    }
    Some(label)
}

/// `/v1/messages · host`: the client endpoint and the host it was sent to.
fn source_text(row: &Row) -> Option<String> {
    match (&row.endpoint, &row.host) {
        (Some(endpoint), Some(host)) => Some(format!("{endpoint} · {host}")),
        (Some(endpoint), None) => Some(endpoint.clone()),
        (None, Some(host)) => Some(host.clone()),
        (None, None) => None,
    }
}

/// The gateway reports a client hang-up as 499. Nothing failed upstream, so it
/// is spelled out rather than shown as an error code.
const CANCELLED_CODE: i64 = 499;
const CANCELLED_LABEL: &str = "取消";

/// The cache cell's failure text: the error type when the switch is on and the
/// row knows one, otherwise the HTTP status code (499 stays "取消").
fn cache_error_text(row: &Row) -> Option<String> {
    if row.error_type_in_cache
        && let Some(kind) = row
            .error_type
            .as_deref()
            .map(str::trim)
            .filter(|kind| !kind.is_empty())
    {
        return Some(kind.to_string());
    }
    error_code(row)
}

/// Error messages belong in the popup; only the code affects table width.
fn error_code(row: &Row) -> Option<String> {
    row.status_code
        .filter(|code| {
            (100..600).contains(code) && (row.status == model::Status::Failed || row.live)
        })
        .map(|code| {
            if code == CANCELLED_CODE {
                CANCELLED_LABEL.to_string()
            } else {
                code.to_string()
            }
        })
}

/// Whether the row's shown status code is a client cancellation.
fn is_cancelled(row: &Row) -> bool {
    row.status_code == Some(CANCELLED_CODE) && (row.status == model::Status::Failed || row.live)
}

/// Ellipsize only at UTF-8 character boundaries. Measure the entire candidate
/// because mixed Latin/CJK font runs have their own overhang allowances.
pub(crate) fn ellipsize(text: &str, max_width: f32, measure: impl Fn(&str) -> f32) -> String {
    if measure(text) <= max_width {
        return text.into();
    }
    const ELLIPSIS: &str = "…";
    if measure(ELLIPSIS) > max_width {
        return String::new();
    }
    let boundaries: Vec<_> = text.char_indices().map(|(index, _)| index).collect();
    let (mut low, mut high) = (0, boundaries.len());
    while low < high {
        let mid = (low + high) / 2;
        let candidate = format!("{}{ELLIPSIS}", &text[..boundaries[mid]]);
        if measure(&candidate) <= max_width {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    let end = low.checked_sub(1).map_or(0, |index| boundaries[index]);
    format!("{}{ELLIPSIS}", &text[..end])
}

/// Width of every column: widest cell plus padding, with a supplier cap.
/// Pure so the fit can be exercised without a device context.
fn column_widths(
    rows: &[Row],
    columns: &[Column],
    now: i64,
    scale: f32,
    measure: impl Fn(&str) -> f32,
) -> Vec<f32> {
    columns
        .iter()
        .map(|column| {
            let mut width = 0.0f32;
            for row in rows {
                let text = column.text(row, now);
                let mut cell = measure(&text);
                if *column == Column::Status {
                    // A compaction row swaps the dot for a triangle; reserve the
                    // wider one so a page without compaction rows does not
                    // shrink the column — and with it the window.
                    cell = cell.max(measure(STATUS_DOT)).max(measure(COMPACT_SHAPE));
                }
                if cell_logo(row, column).is_some() {
                    // The mark and its gap are part of the cell's width, so
                    // the text keeps its own breathing room. An icon-only cell
                    // (an agent alias that maps to an empty name) needs no gap.
                    cell += theme::ICON_SIZE * scale;
                    if !text.is_empty() {
                        cell += theme::ICON_GAP * scale;
                    }
                }
                width = width.max(cell);
            }
            let padded = width + CELL_HPAD * scale * 2.0;
            match column {
                Column::Field(DisplayField::Provider) => padded.min(PROVIDER_MAX_WIDTH * scale),
                Column::Field(DisplayField::Cache) => padded.min(CACHE_MAX_WIDTH * scale),
                _ => padded,
            }
        })
        .collect()
}

/// Draw `first|total` with the bar a shade fainter. `MeasureString` pads a
/// string on both sides and `DrawString` leaves that as a left inset, so
/// advancing by the measured width would gap the pieces; advance by the bare
/// glyph width instead — measured minus the shared padding, which two single
/// bars minus a double bar cancel the advance down to.
fn draw_latency(p: &Painter, fonts: &theme::Fonts, text: &str, area: RectF, color: u32) {
    let (x, y, w, h) = (area.X, area.Y, area.Width, area.Height);
    let f = &fonts.small;
    let Some((first, total)) = text.split_once('|') else {
        p.dual_text(f, text, x, y, w, h, color, theme::ALIGN_NEAR);
        return;
    };
    let m = |s: &str| p.dual_measure(f, s);
    let pad = 2.0 * m("|") - m("||");
    let bar_x = x + m(first) - pad;
    let total_x = bar_x + m("|") - pad;
    for (s, x0, c) in [
        (first, x, color),
        ("|", bar_x, theme::TEXT_FAINT),
        (total, total_x, color),
    ] {
        p.dual_text(f, s, x0, y, (x + w - x0).max(0.0), h, c, theme::ALIGN_NEAR);
    }
}

/// Draw the table and report the client width that fits it, or `None` when
/// there is nothing to size.
pub(super) fn draw(
    p: &Painter,
    fonts: &theme::Fonts,
    m: Metrics,
    v: &ListView,
    logos: &LogoCache,
) -> Option<f32> {
    if v.rows.is_empty() {
        panel::draw_empty(p, fonts, m, v);
        return None;
    }

    let hpad = CELL_HPAD * m.scale;
    let columns = Column::all(v);
    let widths = column_widths(v.rows, &columns, v.now, m.scale, |text| {
        p.dual_measure(&fonts.small, text)
    });

    let providers = panel::provider_palette(v.rows, v.name_color_theme);
    let models = panel::model_palette(v.rows, v.name_color_theme);

    let area = m.rows_area();
    p.clip(RectF {
        X: 0.0,
        Y: area.y,
        Width: area.w,
        Height: area.h,
    });

    for index in 0..v.rows.len() {
        let rect = m.row_rect(index, v.scroll);
        if rect.y + rect.h < area.y || rect.y > area.y + area.h {
            continue;
        }
        let row = &v.rows[index];
        if v.hover == Some(index) || v.selected == Some(index) {
            p.fill_rect(rect.x, rect.y, rect.w, rect.h, theme::CARD_HOVER);
        }
        if row.status == model::Status::Failed {
            // Drawn after the hover/selection fill so the red wash stays
            // readable on the row under the pointer.
            p.fill_rect(rect.x, rect.y, rect.w, rect.h, theme::failed_row_color());
        }
        let mut x = rect.x;
        for (column, width) in columns.iter().zip(&widths) {
            let logo = cell_logo(row, column);
            let text = column.text(row, v.now);
            // An icon-only cell does not reserve the gap that separates the
            // mark from text, matching `column_widths`.
            let icon_advance = if logo.is_some() {
                (theme::ICON_SIZE
                    + if text.is_empty() {
                        0.0
                    } else {
                        theme::ICON_GAP
                    })
                    * m.scale
            } else {
                0.0
            };
            let text = if matches!(
                *column,
                Column::Field(DisplayField::Provider | DisplayField::Cache)
            ) {
                let room = (cell_text_width(*width, m.scale) - icon_advance).max(0.0);
                ellipsize(&text, room, |s| p.dual_measure(&fonts.small, s))
            } else {
                text
            };
            let mut text_x = x + hpad;
            let mut text_w = width - hpad * 2.0;
            if let Some(logo) = logo {
                // Whole device pixels for the square and the picture inside it:
                // a fractional offset makes the mark sit a pixel off centre.
                let side = (theme::ICON_SIZE * m.scale).round();
                // An icon-only cell (an agent alias mapped to an empty name)
                // sits centred in the column, so a wider text row does not
                // leave all the slack on one side.
                let left = if text.is_empty() {
                    (x + (width - side) / 2.0).round()
                } else {
                    text_x.round()
                };
                let top = (rect.y + (rect.h - side) / 2.0).round();
                if let Some(fill) = logo.bg {
                    p.round_rect(
                        left,
                        top,
                        side,
                        side,
                        (theme::ICON_RADIUS * m.scale).round(),
                        fill,
                        true,
                    );
                }
                if let Some(image) = logos.get(&logo.source) {
                    let inset = if logo.bg.is_some() {
                        (theme::ICON_INSET * m.scale).round()
                    } else {
                        0.0
                    };
                    p.draw_image_fit(
                        image,
                        left + inset,
                        top + inset,
                        side - inset * 2.0,
                        side - inset * 2.0,
                    );
                }
                let advance = (theme::ICON_SIZE + theme::ICON_GAP) * m.scale;
                text_x += advance;
                text_w -= advance;
            }
            let color = column.color(row, v, &providers, &models);
            let draw_w = (text_w + CELL_SLACK * m.scale).max(0.0);
            if *column == Column::Field(DisplayField::Latency) {
                let area = RectF {
                    X: text_x,
                    Y: rect.y,
                    Width: draw_w,
                    Height: rect.h,
                };
                draw_latency(p, fonts, &text, area, color);
            } else {
                p.dual_text(
                    &fonts.small,
                    &text,
                    text_x,
                    rect.y,
                    draw_w,
                    rect.h,
                    color,
                    theme::ALIGN_NEAR,
                );
            }
            x += width;
        }
        p.fill_rect(rect.x, rect.y + rect.h - 1.0, rect.w, 1.0, theme::SEPARATOR);
    }
    p.reset_clip();

    Some(m.pad() * 2.0 + widths.iter().sum::<f32>())
}

#[cfg(test)]
#[path = "../tests/ui/table.rs"]
mod tests;
