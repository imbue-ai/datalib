//! A Google Sheet's native JSON (the Sheets API's `spreadsheets.get` with
//! `includeGridData`) as `doc-common` blocks: each tab's cells as one
//! table, as a person sees them. Pure. TRANSLATE.md says what is left
//! out.

use datalib_etl_doc_common::{Block, Inline, Marks, Table};
use datalib_etl_render::html::without_bidi_controls;
use serde_json::Value;

use crate::doc::DocBody;

pub fn convert(native: &Value) -> DocBody {
    let sheets: Vec<&Value> = native
        .get("sheets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let titled = sheets.len() > 1;
    let mut blocks = Vec::new();
    for sheet in sheets {
        if titled {
            let title = sheet
                .pointer("/properties/title")
                .and_then(Value::as_str)
                .unwrap_or("Untitled sheet");
            blocks.push(Block::Heading {
                level: 1,
                content: vec![Inline::plain(&without_bidi_controls(title))],
                id: None,
            });
        }
        if let Some(table) = table(grid(sheet)) {
            blocks.push(table);
        }
    }
    DocBody {
        blocks,
        ..DocBody::default()
    }
}

/// Every cell a tab's grid data shows, by row and column. Each range of
/// grid data says where it starts.
fn grid(sheet: &Value) -> Vec<Vec<Option<Inline>>> {
    let mut grid: Vec<Vec<Option<Inline>>> = Vec::new();
    for data in sheet
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let at = |k: &str| data.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
        let (top, left) = (at("startRow"), at("startColumn"));
        for (r, row) in data
            .get("rowData")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            for (c, cell) in row
                .get("values")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let Some(shown) = cell_of(cell) else {
                    continue;
                };
                let (r, c) = (top + r, left + c);
                if grid.len() <= r {
                    grid.resize(r + 1, Vec::new());
                }
                if grid[r].len() <= c {
                    grid[r].resize(c + 1, None);
                }
                grid[r][c] = Some(shown);
            }
        }
    }
    grid
}

/// What a cell shows: its value as formatted (a formula's result, a
/// number in its format), linked where the cell is a link.
fn cell_of(cell: &Value) -> Option<Inline> {
    let shown = cell
        .get("formattedValue")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())?;
    let link = cell.get("hyperlink").and_then(Value::as_str);
    Some(Inline::Text(
        shown.to_string(),
        Marks {
            link: link.map(str::to_string),
            ..Marks::default()
        },
    ))
}

/// The grid as a table, its first row the header, every column as wide
/// as its widest row. `None` for a tab with no cell showing anything.
fn table(grid: Vec<Vec<Option<Inline>>>) -> Option<Block> {
    let mut rows: Vec<Vec<Vec<Block>>> = grid
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|cell| cell.map(|c| Block::Para(vec![c])).into_iter().collect())
                .collect()
        })
        .collect();
    if rows.is_empty() {
        return None;
    }
    let header = rows.remove(0);
    Some(Block::Table(Table {
        header: Some(header),
        rows,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_doc_common::markdown;
    use serde_json::json;

    fn cell(shown: &str) -> Value {
        json!({"userEnteredValue": {"stringValue": shown}, "formattedValue": shown})
    }

    fn render(native: Value) -> String {
        markdown(&convert(&native).blocks)
    }

    /// What a cell shows is its formatted value: a formula's result, a
    /// number in its format, never the formula.
    #[test]
    fn a_tab_is_a_table_of_what_each_cell_shows() {
        let md = render(json!({"sheets": [{"properties": {"title": "Stores"},
        "data": [{"rowData": [
            {"values": [cell("Item"), cell("Cost")]},
            {"values": [cell("Dilithium"), {
                "userEnteredValue": {"numberValue": 1200.5},
                "effectiveValue": {"numberValue": 1200.5},
                "formattedValue": "₹1,200.50",
                "userEnteredFormat": {"numberFormat": {"type": "CURRENCY"}}}]},
            {"values": [cell("Total"), {
                "userEnteredValue": {"formulaValue": "=SUM(B2:B2)"},
                "formattedValue": "₹1,200.50"}]},
        ]}]}]}));
        assert_eq!(
            md,
            "| Item | Cost |\n| --- | --- |\n| Dilithium | ₹1,200.50 |\n| Total | ₹1,200.50 |"
        );
    }

    #[test]
    fn empty_rows_and_columns_at_the_end_are_dropped() {
        let empty = json!({"userEnteredFormat": {"backgroundColor": {"red": 1}}});
        let md = render(json!({"sheets": [{"data": [{"rowData": [
            {"values": [cell("Officer"), cell("Post"), empty.clone(), empty.clone()]},
            {"values": [cell("Worf"), empty.clone(), cell(" ")]},
            {"values": [empty.clone(), empty]},
            {}
        ]}]}]}));
        assert_eq!(md, "| Officer | Post |\n| --- | --- |\n| Worf |  |");
    }

    #[test]
    fn several_tabs_each_get_a_heading_and_an_empty_one_no_table() {
        let md = render(json!({"sheets": [
            {"properties": {"title": "Alpha shift"},
             "data": [{"rowData": [{"values": [cell("Ops")]}, {"values": [cell("Data")]}]}]},
            {"properties": {"title": "Chart"}},
            {"properties": {"title": "Beta shift"},
             "data": [{"startRow": 1, "startColumn": 1,
                       "rowData": [{"values": [cell("Ops")]}]}]},
        ]}));
        assert_eq!(
            md,
            "# Alpha shift\n\n| Ops |\n| --- |\n| Data |\n\n# Chart\n\n# Beta shift\n\n\
             |  |  |\n| --- | --- |\n|  | Ops |"
        );
    }

    #[test]
    fn a_linked_cell_is_a_link_and_text_reads_as_typed() {
        let md = render(json!({"sheets": [{"data": [{"rowData": [
            {"values": [cell("Log")]},
            {"values": [{"formattedValue": "Stardate 41153.7",
                         "hyperlink": "https://example.test/log"}]},
            {"values": [cell("a | *b*\nc")]},
        ]}]}]}));
        assert_eq!(
            md,
            "| Log |\n| --- |\n| [Stardate 41153.7](https://example.test/log) |\n\
             | a \\| \\*b\\*<br>c |"
        );
    }
}
